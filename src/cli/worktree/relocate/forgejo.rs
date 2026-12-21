use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use serde::Serialize;

use crate::cli::print_json;
use crate::cli::provider_context::ProviderContext;
use crate::infra::config_file::runtime;
use crate::infra::storage::Storage;
use crate::policy::Role;
use crate::providers::api::PhasegentError;
use crate::providers::forgejo::{ForgejoConfig, ForgejoProvider, validate_repository};
use crate::providers::{IssueProvider, ProviderKind};
use crate::task_identity::{self, TaskKey};
use crate::worktree::{
    self, DirectoryLegacyIssue, DirectoryRecord, DirectoryTask, ProcessWorktreeRunner,
    WorktreeError, WorktreeRunner, git, operation_lock, registry,
};

use super::super::storage_error;
use super::{normalize_selected_ids, verified_main_at, verify_linked_git_files};

enum ForgejoError {
    Worktree(WorktreeError),
    Provider(PhasegentError),
}

impl From<WorktreeError> for ForgejoError {
    fn from(error: WorktreeError) -> Self {
        Self::Worktree(error)
    }
}

impl From<PhasegentError> for ForgejoError {
    fn from(error: PhasegentError) -> Self {
        Self::Provider(error)
    }
}

struct Authority {
    instance: String,
    old_project: String,
    new_project: String,
    repo_id: u64,
}

struct AuthorityCheck {
    authority: Authority,
    provider: ForgejoProvider,
}

struct EvaluatedRecord {
    record: DirectoryRecord,
    new_keys: BTreeMap<i64, TaskKey>,
    reason: Option<String>,
}

impl EvaluatedRecord {
    fn eligible(&self) -> bool {
        self.reason.is_none()
    }
}

#[derive(Debug, Serialize)]
struct ForgejoTaskJson {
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

impl From<&DirectoryTask> for ForgejoTaskJson {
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
struct ForgejoLegacyJson {
    issue: u64,
    provider: String,
    project: String,
    external_id: u64,
}

impl From<&DirectoryLegacyIssue> for ForgejoLegacyJson {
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
struct ForgejoDirectoryJson {
    directory_id: String,
    checkout_path: String,
    worktree_path: String,
    branch: String,
    issues: Vec<u64>,
    tasks: Vec<ForgejoTaskJson>,
    legacy_issues: Vec<ForgejoLegacyJson>,
    eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    relocated: bool,
}

#[derive(Debug, Serialize)]
struct ForgejoRelocateJson {
    mode: &'static str,
    instance: String,
    forgejo_from: String,
    new_project: String,
    forgejo_repo_id: u64,
    applied: bool,
    relocated: usize,
    directories: Vec<ForgejoDirectoryJson>,
}

fn message_of(error: &PhasegentError) -> String {
    error
        .json()
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("provider request failed")
        .to_owned()
}

fn load_authority(
    role: Role,
    context: &ProviderContext,
    old_raw: &str,
    repo_id: u64,
    main_path: &Path,
) -> Result<AuthorityCheck, ForgejoError> {
    if repo_id == 0 {
        return Err(PhasegentError::config(
            "worktree relocate --forgejo-repo-id must be a positive repository ID",
        )
        .into());
    }
    if let Some(kind) = context.provider
        && kind != ProviderKind::Forgejo
    {
        return Err(PhasegentError::config(
            "worktree relocate --forgejo-from requires the Forgejo provider",
        )
        .into());
    }
    if context.project_id.is_some() || context.close_status_id.is_some() {
        return Err(PhasegentError::config(
            "Forgejo does not support --project-id or --close-status-id",
        )
        .into());
    }
    let stored = runtime::load_forgejo_config(role)
        .map_err(PhasegentError::config)?
        .ok_or_else(|| {
            PhasegentError::config(
                "Forgejo role configuration is not present; an operator must configure the trusted instance and credential for this role",
            )
        })?;
    let old_project = validate_repository(old_raw)?;
    let old_config = ForgejoConfig::new(&stored.api_base, &old_project)?;
    let instance = old_config.api_base().to_owned();
    if let Some(base) = context.api_base.as_deref() {
        let explicit = ForgejoConfig::new(base, &old_project)?;
        if explicit.api_base() != instance {
            return Err(PhasegentError::config(
                "selected Forgejo endpoint does not match the configured role instance; refusing to send the role credential",
            )
            .into());
        }
    }
    let origin =
        crate::remote::forgejo_origin_evidence_at(main_path).map_err(PhasegentError::config)?;
    let new_project = ForgejoConfig::attest_origin_repository(&instance, &origin)?;
    if let Some(repository) = context.repository.as_deref()
        && repository != new_project
    {
        return Err(PhasegentError::config(
            "worktree relocate --forgejo-from derives the new project from the verified checkout origin; --repository does not match that origin",
        )
        .into());
    }
    let old_owner = old_project
        .split_once('/')
        .map(|(owner, _)| owner)
        .expect("validated Forgejo repository contains a separator");
    let new_owner = new_project
        .split_once('/')
        .map(|(owner, _)| owner)
        .expect("validated Forgejo repository contains a separator");
    if old_owner != new_owner {
        return Err(PhasegentError::config(
            "worktree relocate --forgejo-from must name the old slug under the same owner as the verified checkout origin",
        )
        .into());
    }
    if old_project == new_project {
        return Err(PhasegentError::config(
            "worktree relocate --forgejo-from must differ from the verified checkout origin project",
        )
        .into());
    }
    let token = runtime::load_credential(role, "forgejo")
        .map_err(PhasegentError::auth)?
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| PhasegentError::auth("Forgejo role credential is not configured"))?;
    let old_provider = ForgejoProvider::new(old_config, &token)?;
    old_provider.verify_repository_redirect()?;
    let new_config = ForgejoConfig::new(&instance, &new_project)?;
    let new_provider = ForgejoProvider::new(new_config, &token)?;
    new_provider.verify_repository_id(repo_id)?;
    Ok(AuthorityCheck {
        authority: Authority {
            instance,
            old_project,
            new_project,
            repo_id,
        },
        provider: new_provider,
    })
}

fn verify_linked_record(
    runner: &dyn WorktreeRunner,
    record: &DirectoryRecord,
    main_path: &Path,
    identity: &str,
) -> Result<(), String> {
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
    if path == main_path || path == Path::new(identity) {
        return Err("registered path is a main checkout, not a linked worktree".to_owned());
    }
    let checkout_path = Path::new(&record.checkout_path);
    if !checkout_path.is_absolute() || worktree::canonical_or_self(checkout_path) != main_path {
        return Err(
            "registered checkout path does not match the verified current main checkout".to_owned(),
        );
    }
    let (git_dir, common) = git::checkout_git_dirs(runner, path).map_err(|error| {
        format!(
            "linked Git metadata could not be verified: {}",
            error.message
        )
    })?;
    if common != identity {
        return Err(
            "linked checkout does not resolve to the current repository identity".to_owned(),
        );
    }
    if git_dir == common {
        return Err("registered path is a main checkout, not a linked worktree".to_owned());
    }
    let worktrees_dir = Path::new(identity).join("worktrees");
    if Path::new(&git_dir).parent() != Some(worktrees_dir.as_path()) {
        return Err("linked Git metadata is not under the current worktrees directory".to_owned());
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
    Ok(())
}

fn verify_main_record(
    runner: &dyn WorktreeRunner,
    record: &DirectoryRecord,
    main_path: &Path,
    identity: &str,
) -> Result<(), String> {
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
    if path != main_path {
        return Err("registered path is not the verified main checkout".to_owned());
    }
    if record.repo_identity != identity {
        return Err(
            "registered repository identity does not match the verified current repository identity"
                .to_owned(),
        );
    }
    let checkout_path = Path::new(&record.checkout_path);
    if !checkout_path.is_absolute() || worktree::canonical_or_self(checkout_path) != main_path {
        return Err(
            "registered checkout path does not match the verified current main checkout".to_owned(),
        );
    }
    let (git_dir, common) = git::checkout_git_dirs(runner, path)
        .map_err(|error| format!("main Git metadata could not be verified: {}", error.message))?;
    if common != identity {
        return Err("main checkout does not resolve to the current repository identity".to_owned());
    }
    if git_dir != common {
        return Err("registered path is not the main checkout".to_owned());
    }
    let root = git::checkout_root(runner, path)
        .map_err(|error| format!("checkout root could not be verified: {}", error.message))?;
    if root != path {
        return Err("checkout root does not match the registered path".to_owned());
    }
    let branch = git::current_branch_for(runner, path)
        .map_err(|error| format!("main branch could not be verified: {}", error.message))?;
    if branch != record.branch {
        return Err("main checkout branch does not match the registered branch".to_owned());
    }
    Ok(())
}

fn verify_record(
    runner: &dyn WorktreeRunner,
    record: &DirectoryRecord,
    main_path: &Path,
    identity: &str,
) -> Result<(), String> {
    if Path::new(&record.worktree_path) == main_path {
        verify_main_record(runner, record, main_path, identity)
    } else {
        verify_linked_record(runner, record, main_path, identity)
    }
}

struct EvalContext<'a> {
    runner: &'a dyn WorktreeRunner,
    storage: &'a Storage,
    all_records: &'a [DirectoryRecord],
    main_path: &'a Path,
    identity: &'a str,
    authority: &'a Authority,
    provider: &'a ForgejoProvider,
    issue_cache: BTreeMap<u64, Result<(), String>>,
}

impl EvalContext<'_> {
    fn evaluate(&mut self, record: &DirectoryRecord) -> Result<EvaluatedRecord, WorktreeError> {
        let ineligible = |reason: String| EvaluatedRecord {
            record: record.clone(),
            new_keys: BTreeMap::new(),
            reason: Some(reason),
        };
        if let Err(reason) = verify_record(self.runner, record, self.main_path, self.identity) {
            return Ok(ineligible(reason));
        }
        let canonical = Path::new(&record.worktree_path);
        for other in self.all_records {
            if other.directory_id == record.directory_id {
                continue;
            }
            if worktree::canonical_or_self(Path::new(&other.worktree_path)) == canonical {
                return Ok(ineligible(
                    "registered path collides with another directory registration".to_owned(),
                ));
            }
        }
        if !record.legacy_issues.is_empty() {
            return Ok(ineligible(
                "the directory has legacy issue associations; Forgejo project remap requires durable task associations only"
                    .to_owned(),
            ));
        }
        if record.tasks.is_empty() {
            return Ok(ineligible(
                "the directory has no durable task associations to remap".to_owned(),
            ));
        }
        let mut new_keys = BTreeMap::new();
        for task in &record.tasks {
            if task.task_id <= 0 || task.issue == 0 {
                return Ok(ineligible(
                    "the directory has an invalid durable task association".to_owned(),
                ));
            }
            let binding = task_identity::binding_for_task_id(self.storage, task.task_id)
                .map_err(|error| WorktreeError::new("storage", error))?;
            let Some(binding) = binding else {
                return Ok(ineligible(format!(
                    "the directory references durable task {} with no binding",
                    task.task_id
                )));
            };
            let expected_old = TaskKey::new(
                "forgejo",
                &self.authority.instance,
                &self.authority.old_project,
                &task.issue.to_string(),
            )
            .map_err(|error| WorktreeError::new("state", error))?;
            let key = binding.key();
            if key != &expected_old
                || task.provider.as_deref() != Some("forgejo")
                || task.instance.as_deref() != Some(self.authority.instance.as_str())
                || task.project.as_deref() != Some(self.authority.old_project.as_str())
                || task.external_id.as_deref() != Some(task.issue.to_string().as_str())
            {
                return Ok(ineligible(format!(
                    "the directory contains durable task {} outside the authorized old Forgejo project scope",
                    task.task_id
                )));
            }
            let new_key = TaskKey::new(
                "forgejo",
                &self.authority.instance,
                &self.authority.new_project,
                &task.issue.to_string(),
            )
            .map_err(|error| WorktreeError::new("state", error))?;
            if new_keys.insert(task.task_id, new_key).is_some() {
                return Ok(ineligible(
                    "the directory repeats a durable task association".to_owned(),
                ));
            }
            self.issue_cache.entry(task.issue).or_insert_with(|| {
                self.provider
                    .get_issue(task.issue)
                    .map(|_| ())
                    .map_err(|error| {
                        format!(
                            "issue {} could not be read on the verified new Forgejo project: {}",
                            task.issue,
                            message_of(&error)
                        )
                    })
            });
            if let Some(Err(reason)) = self.issue_cache.get(&task.issue) {
                return Ok(ineligible(reason.clone()));
            }
        }
        Ok(EvaluatedRecord {
            record: record.clone(),
            new_keys,
            reason: None,
        })
    }
}

fn output_json(
    authority: &Authority,
    mut entries: Vec<EvaluatedRecord>,
    applied: bool,
    relocated_ids: Option<&BTreeSet<String>>,
) -> ForgejoRelocateJson {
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
    let directories: Vec<ForgejoDirectoryJson> = entries
        .iter()
        .map(|entry| {
            let relocated =
                relocated_ids.is_some_and(|ids| ids.contains(&entry.record.directory_id));
            ForgejoDirectoryJson {
                directory_id: entry.record.directory_id.clone(),
                checkout_path: entry.record.checkout_path.clone(),
                worktree_path: entry.record.worktree_path.clone(),
                branch: entry.record.branch.clone(),
                issues: entry.record.issue_numbers(),
                tasks: entry
                    .record
                    .tasks
                    .iter()
                    .map(ForgejoTaskJson::from)
                    .collect(),
                legacy_issues: entry
                    .record
                    .legacy_issues
                    .iter()
                    .map(ForgejoLegacyJson::from)
                    .collect(),
                eligible: entry.eligible(),
                reason: entry.reason.clone(),
                relocated,
            }
        })
        .collect();
    ForgejoRelocateJson {
        mode: "forgejo-project",
        instance: authority.instance.clone(),
        forgejo_from: authority.old_project.clone(),
        new_project: authority.new_project.clone(),
        forgejo_repo_id: authority.repo_id,
        applied,
        relocated: directories.iter().filter(|entry| entry.relocated).count(),
        directories,
    }
}

fn preview(
    runner: &dyn WorktreeRunner,
    role: Role,
    context: &ProviderContext,
    old_raw: &str,
    repo_id: u64,
) -> Result<ForgejoRelocateJson, ForgejoError> {
    let cwd = std::env::current_dir().map_err(|error| {
        WorktreeError::new(
            "state",
            format!("could not resolve current directory: {error}"),
        )
    })?;
    let (main_path, identity) = verified_main_at(runner, &cwd)?;
    let check = load_authority(role, context, old_raw, repo_id, &main_path)?;
    let storage = Storage::open_existing_read_only()
        .map_err(|error| WorktreeError::new("storage", error))?
        .ok_or_else(|| WorktreeError::new("storage", "no worktree registry database is present"))?;
    let all_records = registry::load_records(&storage, None)?;
    let current_records: Vec<DirectoryRecord> = all_records
        .iter()
        .filter(|record| record.repo_identity == identity)
        .cloned()
        .collect();
    if current_records.is_empty() {
        return Err(WorktreeError::new(
            "conflict",
            format!("no registered directories match the current repository identity '{identity}'"),
        )
        .into());
    }
    let mut eval = EvalContext {
        runner,
        storage: &storage,
        all_records: &all_records,
        main_path: &main_path,
        identity: &identity,
        authority: &check.authority,
        provider: &check.provider,
        issue_cache: BTreeMap::new(),
    };
    let mut entries = Vec::with_capacity(current_records.len());
    for record in &current_records {
        entries.push(eval.evaluate(record)?);
    }
    Ok(output_json(&check.authority, entries, false, None))
}

fn apply(
    runner: &dyn WorktreeRunner,
    role: Role,
    context: &ProviderContext,
    old_raw: &str,
    repo_id: u64,
    directory_ids: &[String],
) -> Result<ForgejoRelocateJson, ForgejoError> {
    let selected = normalize_selected_ids(directory_ids)?;
    let cwd = std::env::current_dir().map_err(|error| {
        WorktreeError::new(
            "state",
            format!("could not resolve current directory: {error}"),
        )
    })?;
    let (initial_main, initial_identity) = verified_main_at(runner, &cwd)?;
    let _lock = operation_lock::acquire(&initial_identity)?;
    let (main_path, identity) = verified_main_at(runner, &cwd)?;
    if main_path != initial_main || identity != initial_identity {
        return Err(WorktreeError::new(
            "conflict",
            "the main checkout or repository identity changed while acquiring the operation lock",
        )
        .into());
    }
    let check = load_authority(role, context, old_raw, repo_id, &main_path)?;
    let authority = check.authority;
    let provider = check.provider;
    let repo_key = registry::verified_repo_key(&identity).ok_or_else(|| {
        WorktreeError::new(
            "state",
            "the current repository has no verified checkout membership key",
        )
    })?;
    let existing = Storage::open_existing_read_only()
        .map_err(|error| WorktreeError::new("storage", error))?
        .ok_or_else(|| WorktreeError::new("storage", "no worktree registry database is present"))?;
    let all_records = registry::load_records(&existing, None)?;
    let current_records: Vec<DirectoryRecord> = all_records
        .iter()
        .filter(|record| record.repo_identity == identity)
        .cloned()
        .collect();
    if current_records.is_empty() {
        return Err(WorktreeError::new(
            "conflict",
            format!("no registered directories match the current repository identity '{identity}'"),
        )
        .into());
    }
    let mut eval = EvalContext {
        runner,
        storage: &existing,
        all_records: &all_records,
        main_path: &main_path,
        identity: &identity,
        authority: &authority,
        provider: &provider,
        issue_cache: BTreeMap::new(),
    };
    let mut chosen = Vec::with_capacity(selected.len());
    for id in &selected {
        let Some(record) = current_records
            .iter()
            .find(|record| record.directory_id == *id)
        else {
            return Err(WorktreeError::new(
                "conflict",
                format!(
                    "worktree relocate --directory-id '{id}' does not match any registered directory of the current repository identity"
                ),
            )
            .into());
        };
        let evaluated = eval.evaluate(record)?;
        if let Some(reason) = &evaluated.reason {
            return Err(WorktreeError::new(
                "conflict",
                format!("directory '{id}' is not eligible for Forgejo project remap: {reason}"),
            )
            .into());
        }
        chosen.push(evaluated);
    }
    drop(existing);
    let storage = Storage::open().map_err(|error| WorktreeError::new("storage", error))?;
    registry::ensure_schema(&storage).map_err(|error| WorktreeError::new("storage", error))?;
    let now = worktree::now_unix_secs().max(1);
    let rebinds: Vec<registry::ForgejoDirectoryRebind<'_>> = chosen
        .iter()
        .map(|entry| registry::ForgejoDirectoryRebind {
            record: &entry.record,
            new_keys: &entry.new_keys,
        })
        .collect();
    let verify = || -> Result<(), WorktreeError> {
        let (fresh_main, fresh_identity) = verified_main_at(runner, &cwd)?;
        if fresh_main != main_path || fresh_identity != identity {
            return Err(WorktreeError::new(
                "conflict",
                "the main checkout or repository identity changed before the Forgejo task rebind transaction",
            ));
        }
        let origin = crate::remote::forgejo_origin_evidence_at(&fresh_main).map_err(|error| {
            WorktreeError::new(
                "state",
                format!("could not re-verify the checkout origin: {error}"),
            )
        })?;
        let attested = ForgejoConfig::attest_origin_repository(&authority.instance, &origin)
            .map_err(|error| WorktreeError::new("config", message_of(&error)))?;
        if attested != authority.new_project {
            return Err(WorktreeError::new(
                "conflict",
                "the checkout origin project changed before the Forgejo task rebind transaction",
            ));
        }
        let fresh_repo_key = registry::verified_repo_key(&fresh_identity).ok_or_else(|| {
            WorktreeError::new(
                "state",
                "the current repository has no verified checkout membership key",
            )
        })?;
        if fresh_repo_key != repo_key {
            return Err(WorktreeError::new(
                "conflict",
                "the repository membership key changed before the Forgejo task rebind transaction",
            ));
        }
        for entry in &chosen {
            verify_record(runner, &entry.record, &fresh_main, &fresh_identity).map_err(
                |reason| {
                    WorktreeError::new(
                        "conflict",
                        format!(
                            "directory '{}' changed before the Forgejo task rebind transaction: {reason}",
                            entry.record.directory_id
                        ),
                    )
                },
            )?;
        }
        Ok(())
    };
    registry::rebind_forgejo_directory_tasks(
        &storage, &identity, &repo_key, now, &rebinds, verify,
    )?;
    let relocated_ids: BTreeSet<String> = selected.into_iter().collect();
    Ok(output_json(&authority, chosen, true, Some(&relocated_ids)))
}

pub(super) fn execute(
    role: Role,
    context: &ProviderContext,
    apply_requested: bool,
    old_raw: &str,
    repo_id: u64,
    directory_ids: &[String],
) -> i32 {
    let runner = ProcessWorktreeRunner::new();
    let result = if apply_requested {
        apply(&runner, role, context, old_raw, repo_id, directory_ids)
    } else {
        preview(&runner, role, context, old_raw, repo_id)
    };
    match result {
        Ok(outcome) => print_json(&outcome),
        Err(ForgejoError::Worktree(error)) => storage_error(&error),
        Err(ForgejoError::Provider(error)) => crate::cli::provider_error(error),
    }
}
