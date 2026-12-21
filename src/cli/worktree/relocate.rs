use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::cli::print_json;
use crate::infra::storage::Storage;
use crate::worktree::{
    self, DirectoryLegacyIssue, DirectoryRecord, DirectoryTask, ProcessWorktreeRunner,
    WorktreeError, WorktreeRunner, git, operation_lock, registry,
};

use super::storage_error;

mod forgejo;

const MAX_GIT_POINTER_BYTES: usize = 8192;

#[derive(Debug, Serialize)]
struct RelocateTaskJson {
    task_id: i64,
    issue: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_id: Option<String>,
}

impl From<&DirectoryTask> for RelocateTaskJson {
    fn from(task: &DirectoryTask) -> Self {
        Self {
            task_id: task.task_id,
            issue: task.issue,
            provider: task.provider.clone(),
            instance: task.instance.clone(),
            project: task.project.clone(),
            external_id: task.external_id.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
struct RelocateLegacyJson {
    issue: u64,
    provider: String,
    project: String,
    external_id: u64,
}

impl From<&DirectoryLegacyIssue> for RelocateLegacyJson {
    fn from(issue: &DirectoryLegacyIssue) -> Self {
        Self {
            issue: issue.issue,
            provider: issue.provider.clone(),
            project: issue.project.clone(),
            external_id: issue.external_id,
        }
    }
}

#[derive(Debug, Serialize)]
struct RelocateDirectoryJson {
    directory_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_directory_id: Option<String>,
    checkout_path: String,
    worktree_path: String,
    branch: String,
    issues: Vec<u64>,
    tasks: Vec<RelocateTaskJson>,
    legacy_issues: Vec<RelocateLegacyJson>,
    eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    relocated: bool,
}

#[derive(Debug, Serialize)]
struct RelocateJson {
    from: String,
    old_repo_identity: String,
    new_repo_identity: String,
    new_checkout_path: String,
    applied: bool,
    relocated: usize,
    directories: Vec<RelocateDirectoryJson>,
}

struct EvaluatedRecord {
    record: DirectoryRecord,
    new_directory_id: Option<String>,
    reason: Option<String>,
}

impl EvaluatedRecord {
    fn eligible(&self) -> bool {
        self.reason.is_none()
    }
}

struct RelocationEvaluation {
    old_main: String,
    old_identity: String,
    new_main: String,
    new_identity: String,
    entries: Vec<EvaluatedRecord>,
}

fn verified_main_at(
    runner: &dyn WorktreeRunner,
    candidate: &Path,
) -> Result<(PathBuf, String), WorktreeError> {
    let path = candidate.canonicalize().map_err(|error| {
        WorktreeError::new(
            "state",
            format!("could not resolve destination main checkout path: {error}"),
        )
    })?;
    let root = git::checkout_root(runner, &path)?;
    if root != path {
        return Err(WorktreeError::new(
            "state",
            "worktree relocate must run at the destination main checkout root",
        ));
    }
    let (git_dir, common) = git::checkout_git_dirs(runner, &path)?;
    if !worktree::same_directory(Path::new(&git_dir), Path::new(&common)) {
        return Err(WorktreeError::new(
            "state",
            "worktree relocate must run at the destination main checkout root",
        ));
    }
    let identity = worktree::repo_identity(runner, &path)?;
    if !worktree::same_directory(Path::new(&identity), Path::new(&common)) {
        return Err(WorktreeError::new(
            "identity",
            "the destination repository identity does not match its Git common directory",
        ));
    }
    Ok((path, identity))
}

fn normal_absolute(path: &Path) -> bool {
    if !path.is_absolute()
        || !path
            .components()
            .any(|component| matches!(component, Component::Normal(_)))
        || path
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return false;
    }
    let rebuilt: PathBuf = path.components().collect();
    rebuilt.as_os_str() == path.as_os_str()
}

fn validated_old_source(
    raw: &str,
    new_main: &Path,
    new_identity: &str,
) -> Result<(PathBuf, String), WorktreeError> {
    let path = PathBuf::from(raw);
    if !normal_absolute(&path) {
        return Err(WorktreeError::new(
            "argument",
            "worktree relocate --from must be a normal absolute path",
        ));
    }
    if path == new_main {
        return Err(WorktreeError::new(
            "argument",
            "worktree relocate --from must differ from the destination main checkout",
        ));
    }
    let absent = worktree::probe::path_absent(&path).map_err(|reason| {
        WorktreeError::new(
            "state",
            format!("worktree relocate --from is not provably missing: {reason}"),
        )
    })?;
    if !absent {
        return Err(WorktreeError::new(
            "conflict",
            "worktree relocate --from must name a provably missing old main checkout",
        ));
    }
    let old_identity = path.join(".git").to_string_lossy().into_owned();
    if old_identity == new_identity || path == Path::new(new_identity) {
        return Err(WorktreeError::new(
            "argument",
            "worktree relocate --from must be distinct from the destination repository identity",
        ));
    }
    Ok((path, old_identity))
}

fn read_git_pointer(path: &Path, label: &str) -> Result<String, String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| format!("{label} is missing or unreadable"))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_GIT_POINTER_BYTES as u64
    {
        return Err(format!("{label} is not a bounded regular file"));
    }
    let file = std::fs::File::open(path).map_err(|_| format!("{label} cannot be opened"))?;
    let mut bytes = Vec::new();
    file.take((MAX_GIT_POINTER_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("{label} cannot be read"))?;
    if bytes.len() > MAX_GIT_POINTER_BYTES {
        return Err(format!("{label} exceeds its size bound"));
    }
    String::from_utf8(bytes).map_err(|_| format!("{label} is not valid UTF-8"))
}

fn single_pointer_line<'a>(raw: &'a str, label: &str) -> Result<&'a str, String> {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() || line.contains('\n') || line.contains('\r') {
        return Err(format!("{label} is malformed"));
    }
    Ok(line)
}

fn resolve_pointer(base: &Path, target: &str, label: &str) -> Result<PathBuf, String> {
    if target.is_empty() {
        return Err(format!("{label} is malformed"));
    }
    let target = Path::new(target);
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        base.join(target)
    };
    joined
        .canonicalize()
        .map_err(|_| format!("{label} does not resolve to a canonical path"))
}

fn verify_linked_git_files(worktree: &Path, git_dir: &Path) -> Result<(), String> {
    let dot_git = worktree.join(".git");
    let raw = read_git_pointer(&dot_git, "linked .git file")?;
    let line = single_pointer_line(&raw, "linked .git file")?;
    let target = line
        .strip_prefix("gitdir: ")
        .ok_or_else(|| "linked .git file is malformed".to_owned())?;
    let linked_dir = resolve_pointer(worktree, target, "linked .git file")?;
    if linked_dir != git_dir {
        return Err("linked .git file does not match the verified Git directory".to_owned());
    }
    let backlink = git_dir.join("gitdir");
    let raw = read_git_pointer(&backlink, "linked gitdir backlink")?;
    let line = single_pointer_line(&raw, "linked gitdir backlink")?;
    let backlink_target = resolve_pointer(git_dir, line, "linked gitdir backlink")?;
    let expected = dot_git
        .canonicalize()
        .map_err(|_| "linked .git file cannot be canonicalized".to_owned())?;
    if backlink_target != expected {
        return Err("linked gitdir backlink does not point to the registered worktree".to_owned());
    }
    Ok(())
}

fn evaluate_record(
    runner: &dyn WorktreeRunner,
    record: &DirectoryRecord,
    all_records: &[DirectoryRecord],
    old_main: &Path,
    old_identity: &str,
    new_main: &Path,
    new_identity: &str,
) -> Result<String, String> {
    let path = Path::new(&record.worktree_path);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err("registered path is not a normalized absolute path".to_owned());
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("registered path is missing".to_owned());
        }
        Err(_) => return Err("registered path cannot be inspected".to_owned()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("registered path is not a real directory".to_owned());
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| "registered path cannot be canonicalized".to_owned())?;
    if canonical != path {
        return Err("registered path is not canonical".to_owned());
    }
    if path == old_main || path == new_main {
        return Err("registered path is a main checkout, not a linked worktree".to_owned());
    }
    if path == Path::new(old_identity) || path == Path::new(new_identity) {
        return Err("registered path is Git metadata, not a linked worktree".to_owned());
    }
    let (git_dir, common) = git::checkout_git_dirs(runner, path).map_err(|error| {
        format!(
            "linked Git metadata could not be verified: {}",
            error.message
        )
    })?;
    if common == old_identity {
        return Err("linked checkout still resolves to the old repository identity".to_owned());
    }
    if common != new_identity {
        return Err(
            "linked checkout does not resolve to the destination repository identity".to_owned(),
        );
    }
    if git_dir == common {
        return Err("registered path is a main checkout, not a linked worktree".to_owned());
    }
    let worktrees_dir = Path::new(new_identity).join("worktrees");
    if Path::new(&git_dir).parent() != Some(worktrees_dir.as_path()) {
        return Err(
            "linked Git metadata is not under the destination worktrees directory".to_owned(),
        );
    }
    let root = git::checkout_root(runner, path)
        .map_err(|error| format!("checkout root could not be verified: {}", error.message))?;
    if root != path {
        return Err("checkout root does not match the registered path".to_owned());
    }
    verify_linked_git_files(path, Path::new(&git_dir))?;
    let branch = git::current_branch_for(runner, path)
        .map_err(|error| format!("linked branch could not be verified: {}", error.message))?;
    if branch != record.branch {
        return Err("linked checkout branch does not match the registered branch".to_owned());
    }
    let new_directory_id = registry::stable_directory_id(new_identity, &record.worktree_path);
    if new_directory_id == record.directory_id {
        return Err("new deterministic directory ID collides with the old directory ID".to_owned());
    }
    for other in all_records {
        if other.directory_id == record.directory_id {
            continue;
        }
        if other.directory_id == new_directory_id {
            return Err(
                "new deterministic directory ID collides with an existing registration".to_owned(),
            );
        }
        if worktree::canonical_or_self(Path::new(&other.worktree_path)) == canonical {
            if other.repo_identity != old_identity {
                return Err(
                    "registered path is already recorded under another repository identity"
                        .to_owned(),
                );
            }
            return Err("registered path collides with another directory registration".to_owned());
        }
    }
    Ok(new_directory_id)
}

fn evaluate_relocation(
    runner: &dyn WorktreeRunner,
    storage: &Storage,
    old_main_raw: &str,
    new_main: &Path,
    new_identity: &str,
) -> Result<RelocationEvaluation, WorktreeError> {
    let (old_main_path, old_identity) = validated_old_source(old_main_raw, new_main, new_identity)?;
    let all_records = registry::load_records(storage, None)?;
    let old_records: Vec<DirectoryRecord> = all_records
        .iter()
        .filter(|record| record.repo_identity == old_identity)
        .cloned()
        .collect();
    if old_records.is_empty() {
        return Err(WorktreeError::new(
            "conflict",
            format!("no registered directories match the old repository identity '{old_identity}'"),
        ));
    }
    let mut entries = Vec::with_capacity(old_records.len());
    for record in old_records {
        match evaluate_record(
            runner,
            &record,
            &all_records,
            &old_main_path,
            &old_identity,
            new_main,
            new_identity,
        ) {
            Ok(new_directory_id) => entries.push(EvaluatedRecord {
                record,
                new_directory_id: Some(new_directory_id),
                reason: None,
            }),
            Err(reason) => entries.push(EvaluatedRecord {
                record,
                new_directory_id: None,
                reason: Some(reason),
            }),
        }
    }
    entries.sort_by(|left, right| {
        (
            left.record.worktree_path.as_str(),
            left.record.directory_id.as_str(),
        )
            .cmp(&(
                right.record.worktree_path.as_str(),
                right.record.directory_id.as_str(),
            ))
    });
    Ok(RelocationEvaluation {
        old_main: old_main_path.to_string_lossy().into_owned(),
        old_identity,
        new_main: new_main.to_string_lossy().into_owned(),
        new_identity: new_identity.to_owned(),
        entries,
    })
}

fn normalize_selected_ids(ids: &[String]) -> Result<Vec<String>, WorktreeError> {
    if ids.is_empty() {
        return Err(WorktreeError::new(
            "argument",
            "worktree relocate --apply requires at least one --directory-id",
        ));
    }
    let mut selected = Vec::with_capacity(ids.len());
    for raw in ids {
        let id = raw.trim();
        if id.is_empty() || id.chars().any(char::is_whitespace) {
            return Err(WorktreeError::new(
                "argument",
                "worktree relocate --directory-id must be a non-empty identifier without whitespace",
            ));
        }
        if selected.iter().any(|known| known == id) {
            return Err(WorktreeError::new(
                "argument",
                format!(
                    "worktree relocate --directory-id must contain unique IDs; duplicate '{id}'"
                ),
            ));
        }
        selected.push(id.to_owned());
    }
    Ok(selected)
}

fn selected_entries<'a>(
    evaluation: &'a RelocationEvaluation,
    selected: &[String],
) -> Result<Vec<&'a EvaluatedRecord>, WorktreeError> {
    let by_id: BTreeMap<&str, &EvaluatedRecord> = evaluation
        .entries
        .iter()
        .map(|entry| (entry.record.directory_id.as_str(), entry))
        .collect();
    let mut entries = Vec::with_capacity(selected.len());
    for id in selected {
        let Some(entry) = by_id.get(id.as_str()) else {
            return Err(WorktreeError::new(
                "conflict",
                format!(
                    "worktree relocate --directory-id '{id}' does not match any registered directory of the old repository identity"
                ),
            ));
        };
        if let Some(reason) = &entry.reason {
            return Err(WorktreeError::new(
                "conflict",
                format!("directory '{id}' is not eligible for relocation: {reason}"),
            ));
        }
        if entry.new_directory_id.is_none() {
            return Err(WorktreeError::new(
                "conflict",
                format!("directory '{id}' has no deterministic relocation target"),
            ));
        }
        entries.push(*entry);
    }
    Ok(entries)
}

fn commit_relocation(
    storage: &Storage,
    evaluation: &RelocationEvaluation,
    selected_entries: &[&EvaluatedRecord],
) -> Result<(), WorktreeError> {
    let mut moves = Vec::with_capacity(selected_entries.len());
    for entry in selected_entries {
        let Some(new_directory_id) = entry.new_directory_id.as_deref() else {
            return Err(WorktreeError::new(
                "conflict",
                "relocation target disappeared after eligibility validation",
            ));
        };
        moves.push(registry::DirectoryRelocation {
            record: &entry.record,
            new_directory_id,
        });
    }
    registry::ensure_schema(storage).map_err(|error| WorktreeError::new("storage", error))?;
    registry::relocate_directory_records(
        storage,
        &evaluation.old_identity,
        &evaluation.new_identity,
        &evaluation.new_main,
        &moves,
    )
}

fn output_json(
    evaluation: &RelocationEvaluation,
    applied: bool,
    relocated_ids: Option<&BTreeSet<String>>,
) -> RelocateJson {
    let directories: Vec<RelocateDirectoryJson> = evaluation
        .entries
        .iter()
        .map(|entry| {
            let relocated =
                relocated_ids.is_some_and(|ids| ids.contains(&entry.record.directory_id));
            RelocateDirectoryJson {
                directory_id: entry.record.directory_id.clone(),
                new_directory_id: entry.new_directory_id.clone(),
                checkout_path: entry.record.checkout_path.clone(),
                worktree_path: entry.record.worktree_path.clone(),
                branch: entry.record.branch.clone(),
                issues: entry.record.issue_numbers(),
                tasks: entry
                    .record
                    .tasks
                    .iter()
                    .map(RelocateTaskJson::from)
                    .collect(),
                legacy_issues: entry
                    .record
                    .legacy_issues
                    .iter()
                    .map(RelocateLegacyJson::from)
                    .collect(),
                eligible: entry.eligible(),
                reason: entry.reason.clone(),
                relocated,
            }
        })
        .collect();
    RelocateJson {
        from: evaluation.old_main.clone(),
        old_repo_identity: evaluation.old_identity.clone(),
        new_repo_identity: evaluation.new_identity.clone(),
        new_checkout_path: evaluation.new_main.clone(),
        applied,
        relocated: directories.iter().filter(|entry| entry.relocated).count(),
        directories,
    }
}

fn preview(runner: &dyn WorktreeRunner, from: &str) -> Result<RelocateJson, WorktreeError> {
    let cwd = std::env::current_dir().map_err(|error| {
        WorktreeError::new(
            "state",
            format!("could not resolve current directory: {error}"),
        )
    })?;
    let (new_main, new_identity) = verified_main_at(runner, &cwd)?;
    validated_old_source(from, &new_main, &new_identity)?;
    let storage = Storage::open_existing_read_only()
        .map_err(|error| WorktreeError::new("storage", error))?
        .ok_or_else(|| WorktreeError::new("storage", "no worktree registry database is present"))?;
    let evaluation = evaluate_relocation(runner, &storage, from, &new_main, &new_identity)?;
    Ok(output_json(&evaluation, false, None))
}

fn apply(
    runner: &dyn WorktreeRunner,
    from: &str,
    directory_ids: &[String],
) -> Result<RelocateJson, WorktreeError> {
    let selected = normalize_selected_ids(directory_ids)?;
    let cwd = std::env::current_dir().map_err(|error| {
        WorktreeError::new(
            "state",
            format!("could not resolve current directory: {error}"),
        )
    })?;
    let (initial_main, initial_new_identity) = verified_main_at(runner, &cwd)?;
    let (initial_old_main, initial_old_identity) =
        validated_old_source(from, &initial_main, &initial_new_identity)?;
    let (first, second) = if initial_old_identity < initial_new_identity {
        (&initial_old_identity, &initial_new_identity)
    } else {
        (&initial_new_identity, &initial_old_identity)
    };
    let _first_lock = operation_lock::acquire(first)?;
    let _second_lock = operation_lock::acquire(second)?;
    let (fresh_main, fresh_new_identity) = verified_main_at(runner, &cwd)?;
    if fresh_main != initial_main || fresh_new_identity != initial_new_identity {
        return Err(WorktreeError::new(
            "conflict",
            "the destination main checkout changed while acquiring the operation locks",
        ));
    }
    let (fresh_old_main, fresh_old_identity) =
        validated_old_source(from, &fresh_main, &fresh_new_identity)?;
    if fresh_old_main != initial_old_main || fresh_old_identity != initial_old_identity {
        return Err(WorktreeError::new(
            "conflict",
            "the old source changed while acquiring the operation locks",
        ));
    }
    let existing = Storage::open_existing_read_only()
        .map_err(|error| WorktreeError::new("storage", error))?
        .ok_or_else(|| WorktreeError::new("storage", "no worktree registry database is present"))?;
    let evaluation =
        evaluate_relocation(runner, &existing, from, &fresh_main, &fresh_new_identity)?;
    let chosen = selected_entries(&evaluation, &selected)?;
    drop(existing);
    let storage = Storage::open().map_err(|error| WorktreeError::new("storage", error))?;
    commit_relocation(&storage, &evaluation, &chosen)?;
    let relocated_ids: BTreeSet<String> = selected.into_iter().collect();
    Ok(output_json(&evaluation, true, Some(&relocated_ids)))
}

pub(crate) fn execute_relocate(apply_requested: bool, from: &str, directory_ids: &[String]) -> i32 {
    let runner = ProcessWorktreeRunner::new();
    let result = if apply_requested {
        apply(&runner, from, directory_ids)
    } else {
        preview(&runner, from)
    };
    match result {
        Ok(outcome) => print_json(&outcome),
        Err(error) => storage_error(&error),
    }
}

pub(crate) fn execute_forgejo_relocate(
    role: crate::policy::Role,
    context: &crate::cli::provider_context::ProviderContext,
    apply_requested: bool,
    old_raw: &str,
    repo_id: u64,
    directory_ids: &[String],
) -> i32 {
    forgejo::execute(
        role,
        context,
        apply_requested,
        old_raw,
        repo_id,
        directory_ids,
    )
}
