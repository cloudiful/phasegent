//! The reconciliation pass itself.
//!
//! [`run_sync_resolved`] walks the resolved repository scopes, asks the
//! provider for each registered issue's state, and hands every closed issue to
//! the shared close-time cleanup guards. `--no-clean` classifies the same
//! candidates and writes nothing.

use std::collections::{BTreeMap, BTreeSet};

use crate::infra::storage::Storage;
use crate::lifecycle::AutoCleanupOutcome;
use crate::lifecycle::CleanupMode;
use crate::lifecycle::cleanup::candidate;
use crate::lifecycle::cleanup::{
    CleanupContext, associated_sessions, cleanup_closed_issue_worktrees_in_context,
};
use crate::providers::api::PhasegentError;
use crate::providers::{IssueProvider, IssueSummary};
use crate::worktree::host::production;
use crate::worktree::{WorktreeError, WorktreeRunner};

use super::scopes::{IntoProviderError, RepoScope, resolve_scopes};
use super::{SyncDirectoryReport, SyncIssueReport, SyncMode, SyncReport, SyncSkippedAssociation};

pub(crate) struct SyncSetup {
    pub(crate) storage: Storage,
    pub(crate) scopes: Vec<RepoScope>,
    pub(crate) skipped: Vec<super::SyncSkippedRepo>,
}

pub(crate) fn resolve_setup(
    runner: &dyn WorktreeRunner,
    storage: Storage,
    all: bool,
    cwd: &std::path::Path,
) -> Result<SyncSetup, PhasegentError> {
    match resolve_scopes(runner, &storage, all, cwd) {
        Ok((scopes, skipped)) => Ok(SyncSetup {
            storage,
            scopes,
            skipped,
        }),
        Err(error) => Err(error.into_provider_error()),
    }
}

/// The provider facts one sync pass carries: its resolved `(provider,
/// project)` scope, whether the selection keeps legacy numeric associations,
/// and the role/context used to build closure evidence.
pub(crate) struct SyncProviderScope<'a> {
    pub scope: Option<(&'a str, &'a str)>,
    pub legacy_numeric_leases: bool,
    pub role: crate::policy::Role,
    pub context: &'a crate::cli::provider_context::ProviderContext,
    pub legacy_resolver: Option<&'a dyn LegacyProviderResolver>,
}

pub(crate) struct LegacyScope {
    pub dispatcher: crate::providers::ProviderDispatcher,
    pub scope: Option<(String, String)>,
    pub legacy_numeric_leases: bool,
}

pub(crate) trait LegacyProviderResolver {
    fn resolve_for_repo(
        &self,
        repo_path: &std::path::Path,
        recorded_provider: &str,
        recorded_project: &str,
    ) -> Result<LegacyScope, PhasegentError>;
}

pub(crate) fn run_sync_resolved(
    get_issue: &dyn Fn(u64) -> Result<IssueSummary, PhasegentError>,
    task_provider: Option<&dyn TaskProviderResolver>,
    provider: SyncProviderScope<'_>,
    runner: &dyn WorktreeRunner,
    setup: &mut SyncSetup,
    mode: SyncMode,
    all: bool,
) -> Result<SyncReport, PhasegentError> {
    let SyncSetup {
        storage,
        scopes,
        skipped,
    } = setup;
    run_sync_scopes(
        get_issue,
        task_provider,
        provider,
        runner,
        storage,
        scopes,
        std::mem::take(skipped),
        mode,
        all,
    )
}

pub(crate) trait TaskProviderResolver {
    fn provider_for(
        &self,
        connection: &rusqlite::Connection,
        task_id: i64,
    ) -> Result<crate::providers::ProviderDispatcher, PhasegentError>;
}

enum SyncCandidate<'a> {
    Task(&'a crate::worktree::DirectoryTask),
    Legacy(u64),
}

const MAX_SYNC_READERS: usize = 4;

enum ReadSlot<'scope> {
    Ready(Result<IssueSummary, PhasegentError>),
    Failed(PhasegentError),
    Handle(std::thread::ScopedJoinHandle<'scope, Result<IssueSummary, PhasegentError>>),
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_sync_scopes(
    get_issue: &dyn Fn(u64) -> Result<IssueSummary, PhasegentError>,
    task_provider: Option<&dyn TaskProviderResolver>,
    provider: SyncProviderScope<'_>,
    runner: &dyn WorktreeRunner,
    storage: &Storage,
    scopes: &[RepoScope],
    skipped: Vec<super::SyncSkippedRepo>,
    mode: SyncMode,
    all: bool,
) -> Result<SyncReport, PhasegentError> {
    let mut report = SyncReport::new(mode, all);
    report.skipped_repos = skipped;
    let mut skipped_seen: BTreeSet<(String, u64, String, String, u64, String)> = BTreeSet::new();
    let mut kept_unique: BTreeSet<(String, String)> = BTreeSet::new();
    let mut removed_unique: BTreeSet<(String, String)> = BTreeSet::new();
    let api = production();
    for scope in scopes {
        let inventory = candidate::DeferredInventory {
            api: &api,
            pending: std::cell::RefCell::new(Vec::new()),
        };
        let verified_main: Option<std::path::PathBuf> = if scope.records.is_empty() {
            None
        } else {
            match crate::lifecycle::cleanup::target::resolve_main_checkout(
                runner,
                &scope.repo_path,
                &scope.repo_identity,
            ) {
                crate::lifecycle::cleanup::target::MoveTarget::Main(path) => Some(path),
                crate::lifecycle::cleanup::target::MoveTarget::Unavailable(_) => None,
            }
        };
        let non_main_records: Vec<&crate::worktree::DirectoryRecord> = scope
            .records
            .iter()
            .filter(|record| {
                let Some(main) = verified_main.as_deref() else {
                    return true;
                };
                let canonical = record.canonical_path();
                if crate::worktree::same_directory(canonical.as_path(), main) {
                    return false;
                }
                let canonical_main = crate::worktree::canonical_or_self(main);
                if canonical.starts_with(&canonical_main) {
                    let guard =
                        candidate::local_guard(runner, &scope.repo_identity, canonical.as_path());
                    return !matches!(
                        guard.protected_code,
                        Some("main_checkout" | "main_subdirectory")
                    );
                }
                true
            })
            .collect();
        let mut tasks: BTreeMap<i64, &crate::worktree::DirectoryTask> = BTreeMap::new();
        for task in non_main_records
            .iter()
            .flat_map(|record| record.tasks.iter())
        {
            tasks.entry(task.task_id).or_insert(task);
        }
        let use_legacy_resolver = all && provider.legacy_resolver.is_some();
        let mut resolved_scopes: Vec<LegacyScope> = Vec::new();
        let mut resolution_cache: BTreeMap<(String, String), Result<usize, String>> =
            BTreeMap::new();
        let mut legacy_issue_scope: BTreeMap<u64, BTreeSet<Option<(String, String)>>> =
            BTreeMap::new();
        let mut legacy_issue_resolved: BTreeMap<u64, Option<usize>> = BTreeMap::new();
        let mut passing_associations: Vec<(u64, String, String, u64)> = Vec::new();
        for association in non_main_records
            .iter()
            .flat_map(|record| record.legacy_issues.iter())
        {
            let scoped = !association.provider.is_empty()
                || !association.project.is_empty()
                || association.external_id != 0;
            let basic_reason = scoped.then(|| scoped_association_basic_reason(association));
            let basic_reason = basic_reason.flatten();
            if let Some(reason) = basic_reason {
                record_skip(
                    &mut report,
                    &mut skipped_seen,
                    &scope.repo_identity,
                    reported_provider(association, provider.scope),
                    association.issue,
                    &association.project,
                    association.external_id,
                    reason,
                );
                continue;
            }
            if use_legacy_resolver {
                let resolver = provider.legacy_resolver.expect("legacy resolver present");
                let cache_key = (association.provider.clone(), association.project.clone());
                let cached = resolution_cache.entry(cache_key).or_insert_with(|| {
                    match resolver.resolve_for_repo(
                        &scope.repo_path,
                        &association.provider,
                        &association.project,
                    ) {
                        Ok(resolved) => {
                            resolved_scopes.push(resolved);
                            Ok(resolved_scopes.len() - 1)
                        }
                        Err(error) => Err(provider_error_message(&error)),
                    }
                });
                match cached {
                    Err(message) => {
                        let reason = crate::worktree::bounded(&format!(
                            "could not resolve a provider scope for this repository checkout: {message}; legacy association was not used to authorize cleanup"
                        ));
                        record_skip(
                            &mut report,
                            &mut skipped_seen,
                            &scope.repo_identity,
                            reported_provider(association, provider.scope),
                            association.issue,
                            &association.project,
                            association.external_id,
                            reason,
                        );
                    }
                    Ok(index) => {
                        let resolved = &resolved_scopes[*index];
                        let resolved_scope = resolved
                            .scope
                            .as_ref()
                            .map(|(name, project)| (name.as_str(), project.as_str()));
                        let skip_reason = legacy_association_skip_reason(
                            association,
                            resolved_scope,
                            resolved.legacy_numeric_leases,
                        );
                        match skip_reason {
                            Some(reason) => record_skip(
                                &mut report,
                                &mut skipped_seen,
                                &scope.repo_identity,
                                reported_provider(association, resolved_scope),
                                association.issue,
                                &association.project,
                                association.external_id,
                                reason,
                            ),
                            None => {
                                legacy_issue_scope
                                    .entry(association.issue)
                                    .or_default()
                                    .insert(resolved.scope.clone());
                                legacy_issue_resolved
                                    .entry(association.issue)
                                    .or_insert(Some(*index));
                                passing_associations.push((
                                    association.issue,
                                    association.provider.clone(),
                                    association.project.clone(),
                                    association.external_id,
                                ));
                            }
                        }
                    }
                }
            } else {
                let skip_reason = legacy_association_skip_reason(
                    association,
                    provider.scope,
                    provider.legacy_numeric_leases,
                );
                match skip_reason {
                    Some(reason) => record_skip(
                        &mut report,
                        &mut skipped_seen,
                        &scope.repo_identity,
                        reported_provider(association, provider.scope),
                        association.issue,
                        &association.project,
                        association.external_id,
                        reason,
                    ),
                    None => {
                        legacy_issue_scope
                            .entry(association.issue)
                            .or_default()
                            .insert(
                                provider
                                    .scope
                                    .map(|(name, project)| (name.to_owned(), project.to_owned())),
                            );
                        legacy_issue_resolved
                            .entry(association.issue)
                            .or_insert(None);
                        passing_associations.push((
                            association.issue,
                            association.provider.clone(),
                            association.project.clone(),
                            association.external_id,
                        ));
                    }
                }
            }
        }
        let conflicted_issues: BTreeSet<u64> = legacy_issue_scope
            .iter()
            .filter(|(_, scopes)| scopes.len() > 1)
            .map(|(issue, _)| *issue)
            .collect();
        for issue in &conflicted_issues {
            legacy_issue_resolved.remove(issue);
        }
        for (issue, assoc_provider, assoc_project, external_id) in &passing_associations {
            if conflicted_issues.contains(issue) {
                let reason = crate::worktree::bounded(&format!(
                    "conflicting recorded provider scopes for issue {issue}; legacy association was not used to authorize cleanup"
                ));
                record_skip(
                    &mut report,
                    &mut skipped_seen,
                    &scope.repo_identity,
                    if assoc_provider.is_empty() {
                        provider
                            .scope
                            .map(|(name, _)| name)
                            .unwrap_or("unknown")
                            .to_owned()
                    } else {
                        assoc_provider.clone()
                    },
                    *issue,
                    assoc_project,
                    *external_id,
                    reason,
                );
            }
        }
        let legacy_issues: BTreeSet<u64> = legacy_issue_resolved.keys().copied().collect();
        let mut candidates: Vec<SyncCandidate<'_>> =
            tasks.values().copied().map(SyncCandidate::Task).collect();
        let task_issues: BTreeSet<u64> = tasks.values().map(|task| task.issue).collect();
        for issue in legacy_issues {
            if !task_issues.contains(&issue) {
                candidates.push(SyncCandidate::Legacy(issue));
            }
        }
        candidates.sort_by_key(|candidate| match candidate {
            SyncCandidate::Task(task) => (task.issue, 0u8, task.task_id),
            SyncCandidate::Legacy(issue) => (*issue, 1u8, 0),
        });
        let candidate_total = candidates.len();
        let mut candidates_read = 0usize;
        if all && candidate_total > 0 {
            crate::output::progress::stage(&format!(
                "issue sync: reading issues 0/{candidate_total}"
            ));
        }
        let mut pending = candidates.into_iter();
        let outcome: Result<(), PhasegentError> = std::thread::scope(|threads| {
            let mut in_flight: std::collections::VecDeque<(SyncCandidate<'_>, ReadSlot<'_>)> =
                std::collections::VecDeque::new();
            loop {
                while in_flight.len() < MAX_SYNC_READERS {
                    let Some(candidate) = pending.next() else {
                        break;
                    };
                    let (read_issue, read_task_id) = match &candidate {
                        SyncCandidate::Task(task) => (task.issue, Some(task.task_id)),
                        SyncCandidate::Legacy(issue) => (*issue, None),
                    };
                    let slot = match read_task_id.zip(task_provider) {
                        Some((task_id, resolver)) => {
                            match resolver.provider_for(&storage.connection, task_id) {
                                Ok(dispatcher) => ReadSlot::Handle(
                                    threads.spawn(move || dispatcher.get_issue(read_issue)),
                                ),
                                Err(error) => ReadSlot::Failed(error),
                            }
                        }
                        None => match &candidate {
                            SyncCandidate::Legacy(candidate_issue) => {
                                match legacy_issue_resolved
                                    .get(candidate_issue)
                                    .copied()
                                    .flatten()
                                {
                                    Some(index) => ReadSlot::Ready(
                                        resolved_scopes[index].dispatcher.get_issue(read_issue),
                                    ),
                                    None => ReadSlot::Ready(get_issue(read_issue)),
                                }
                            }
                            _ => ReadSlot::Ready(get_issue(read_issue)),
                        },
                    };
                    in_flight.push_back((candidate, slot));
                }
                let Some((candidate, slot)) = in_flight.pop_front() else {
                    break;
                };
                let (issue, task) = match candidate {
                    SyncCandidate::Task(task) => (task.issue, Some(task)),
                    SyncCandidate::Legacy(issue) => (issue, None),
                };
                let candidate_resolved_index = if task.is_none() {
                    legacy_issue_resolved.get(&issue).copied().flatten()
                } else {
                    None
                };
                let candidate_scope_owned: Option<(String, String)> = match candidate_resolved_index
                {
                    Some(index) => resolved_scopes[index].scope.clone(),
                    None => provider
                        .scope
                        .map(|(name, project)| (name.to_owned(), project.to_owned())),
                };
                let candidate_leases = match candidate_resolved_index {
                    Some(index) => resolved_scopes[index].legacy_numeric_leases,
                    None => provider.legacy_numeric_leases,
                };
                let candidate_scope = candidate_scope_owned
                    .as_ref()
                    .map(|(name, project)| (name.as_str(), project.as_str()));
                let read = match slot {
                    ReadSlot::Failed(error) => return Err(error),
                    ReadSlot::Ready(read) => read,
                    ReadSlot::Handle(handle) => match handle.join() {
                        Ok(read) => read,
                        Err(payload) => std::panic::resume_unwind(payload),
                    },
                };
                candidates_read += 1;
                if all {
                    crate::output::progress::stage(&format!(
                        "issue sync: reading issues {candidates_read}/{candidate_total}"
                    ));
                }
                let summary = match read {
                    Ok(summary) => {
                        report.checked += 1;
                        summary
                    }
                    Err(PhasegentError::NotFound { .. }) => {
                        report.checked += 1;
                        report.not_found += 1;
                        continue;
                    }
                    Err(error) => {
                        if all && let Some((operation, status, redirect)) = repository_skip(&error)
                        {
                            let reported_provider = candidate_provider(task, candidate_scope);
                            let reason = crate::worktree::bounded(&if redirect {
                                format!(
                                    "{operation} returned HTTP {status} redirect; skipped in --all mode"
                                )
                            } else {
                                format!(
                                    "{operation} returned HTTP {status} not found; skipped in --all mode"
                                )
                            });
                            let dedup_key = (
                                scope.repo_identity.clone(),
                                issue,
                                reported_provider.clone(),
                                String::new(),
                                0,
                                reason.clone(),
                            );
                            if skipped_seen.insert(dedup_key) {
                                report.skipped_associations.push(SyncSkippedAssociation {
                                    repo_identity: scope.repo_identity.clone(),
                                    provider: reported_provider,
                                    issue,
                                    reason,
                                });
                            }
                            continue;
                        }
                        return Err(error);
                    }
                };
                if !summary.state.eq_ignore_ascii_case("closed") {
                    report.not_closed += 1;
                    continue;
                }
                let allowed_scope =
                    allowed_scope_for(task, issue, candidate_scope, candidate_leases);
                let (entry, removed_paths) = if mode != SyncMode::Report {
                    let context = match CleanupContext::load(storage, &scope.repo_identity) {
                        Ok(context) => context,
                        Err(reason) => {
                            report.skipped_repos.push(super::SyncSkippedRepo {
                                repo_identity: scope.repo_identity.clone(),
                                reason: format!("issue {issue}: {reason}"),
                            });
                            continue;
                        }
                    };
                    let closure = crate::cli::issue_closure::CurrentIssueClosure::new_task_aware(
                        &scope.repo_path,
                        provider.role,
                        provider.context.clone(),
                    );
                    let cleanup_root = verified_main.as_deref().unwrap_or(&scope.repo_path);
                    let outcome = cleanup_closed_issue_worktrees_in_context(
                        runner,
                        &inventory,
                        if mode == SyncMode::Acquire {
                            CleanupMode::Acquire
                        } else {
                            CleanupMode::Sync
                        },
                        Some(storage),
                        context,
                        cleanup_root,
                        issue,
                        None,
                        &closure,
                        allowed_scope.as_ref(),
                    );
                    issue_entry(&scope.repo_identity, issue, &summary.state, outcome)
                } else {
                    (
                        report_entry(
                            runner,
                            &scope.repo_identity,
                            &scope.records,
                            verified_main.as_deref(),
                            issue,
                            &summary.state,
                            allowed_scope.as_ref(),
                        ),
                        Vec::new(),
                    )
                };
                report.cleaned += entry.cleaned;
                for directory in &entry.directories {
                    if directory.action == "kept" || directory.action == "would_keep" {
                        kept_unique
                            .insert((scope.repo_identity.clone(), canonical_key(&directory.path)));
                    }
                }
                for path in &removed_paths {
                    removed_unique.insert((scope.repo_identity.clone(), canonical_key(path)));
                }
                report.issues.push(entry);
            }
            Ok(())
        });
        outcome?;
    }
    report.skipped_associations.sort_by(|left, right| {
        (
            left.repo_identity.as_str(),
            left.issue,
            left.provider.as_str(),
            left.reason.as_str(),
        )
            .cmp(&(
                right.repo_identity.as_str(),
                right.issue,
                right.provider.as_str(),
                right.reason.as_str(),
            ))
    });
    report.kept = kept_unique.difference(&removed_unique).count() as u64;
    Ok(report)
}

fn canonical_key(path: &str) -> String {
    crate::worktree::canonical_or_self(std::path::Path::new(path))
        .to_string_lossy()
        .into_owned()
}

fn repository_skip(error: &PhasegentError) -> Option<(&'static str, u16, bool)> {
    match error {
        PhasegentError::Http {
            operation, status, ..
        } if operation == "repository get" && matches!(*status, 301 | 308) => {
            Some(("repository get", *status, true))
        }
        PhasegentError::Http {
            operation, status, ..
        } if *status == 404 && operation == "repository get" => {
            Some(("repository get", *status, false))
        }
        PhasegentError::Http {
            operation, status, ..
        } if *status == 404 && operation == "project get" => Some(("project get", *status, false)),
        _ => None,
    }
}

fn candidate_provider(
    task: Option<&crate::worktree::DirectoryTask>,
    effective_scope: Option<(&str, &str)>,
) -> String {
    if let Some(provider) = task
        .and_then(|task| task.provider.as_deref())
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
    {
        return provider.to_owned();
    }
    effective_scope
        .map(|(provider, _)| provider.to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn provider_error_message(error: &PhasegentError) -> String {
    let message = error
        .json()
        .get("message")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| "provider request failed".to_owned());
    crate::lifecycle::bounded(&message.replace('\n', " "))
}

fn reported_provider(
    association: &crate::worktree::DirectoryLegacyIssue,
    scope: Option<(&str, &str)>,
) -> String {
    if association.provider.is_empty() {
        scope
            .map(|(provider_name, _)| provider_name)
            .unwrap_or("unknown")
            .to_owned()
    } else {
        association.provider.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn record_skip(
    report: &mut SyncReport,
    seen: &mut BTreeSet<(String, u64, String, String, u64, String)>,
    repo_identity: &str,
    provider: String,
    issue: u64,
    project: &str,
    external_id: u64,
    reason: String,
) {
    let dedup_key = (
        repo_identity.to_owned(),
        issue,
        provider.clone(),
        project.to_owned(),
        external_id,
        reason.clone(),
    );
    if seen.insert(dedup_key) {
        report.skipped_associations.push(SyncSkippedAssociation {
            repo_identity: repo_identity.to_owned(),
            provider,
            issue,
            reason,
        });
    }
}

fn scoped_association_basic_reason(
    association: &crate::worktree::DirectoryLegacyIssue,
) -> Option<String> {
    let recorded = format!(
        "provider '{}' project '{}' external id {}",
        association.provider, association.project, association.external_id
    );
    if association.provider.is_empty() || association.project.is_empty() {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: the recorded provider/project scope is incomplete",
            association.issue
        ));
    }
    if association.external_id == 0 || association.external_id != association.issue {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: the recorded external id does not match the issue number",
            association.issue
        ));
    }
    if let Err(error) = crate::worktree::WorktreeScope::new(
        &association.provider,
        &association.project,
        association.external_id,
    ) {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: {}",
            association.issue, error.message
        ));
    }
    None
}

fn legacy_association_skip_reason(
    association: &crate::worktree::DirectoryLegacyIssue,
    provider_scope: Option<(&str, &str)>,
    legacy_numeric_leases: bool,
) -> Option<String> {
    let scoped = !association.provider.is_empty()
        || !association.project.is_empty()
        || association.external_id != 0;
    if !scoped {
        if legacy_numeric_leases {
            return None;
        }
        let provider = match provider_scope {
            Some((provider, _)) => format!("provider '{provider}'"),
            None => "the selected provider".to_owned(),
        };
        return Some(format!(
            "unscoped legacy association is incompatible with {provider}: legacy numeric leases are not supported"
        ));
    }
    let recorded = format!(
        "provider '{}' project '{}' external id {}",
        association.provider, association.project, association.external_id
    );
    if association.provider.is_empty() || association.project.is_empty() {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: the recorded provider/project scope is incomplete",
            association.issue
        ));
    }
    if association.external_id == 0 || association.external_id != association.issue {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: the recorded external id does not match the issue number",
            association.issue
        ));
    }
    if let Err(error) = crate::worktree::WorktreeScope::new(
        &association.provider,
        &association.project,
        association.external_id,
    ) {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: {}",
            association.issue, error.message
        ));
    }
    let Some((provider, project)) = provider_scope else {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: the selected provider has no verified provider/project scope",
            association.issue
        ));
    };
    if association.provider != provider || association.project != project {
        return Some(format!(
            "incompatible scoped legacy association ({recorded}) for issue {}: does not match resolved provider scope '{provider}/{project}'",
            association.issue
        ));
    }
    None
}

fn report_entry(
    runner: &dyn WorktreeRunner,
    repo_identity: &str,
    records: &[crate::worktree::DirectoryRecord],
    verified_main: Option<&std::path::Path>,
    issue: u64,
    remote_state: &str,
    allowed_scope: Option<&crate::worktree::WorktreeScope>,
) -> SyncIssueReport {
    let context = CleanupContext {
        identity: repo_identity.to_owned(),
        records: records.to_vec(),
    };
    let mut directories = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for record in records.iter().filter(|record| record.has_issue(issue)) {
        if verified_main.is_some_and(|main| {
            crate::worktree::same_directory(record.canonical_path().as_path(), main)
        }) {
            continue;
        }
        if !seen.insert(canonical_key(&record.worktree_path)) {
            continue;
        }
        let directory = std::path::PathBuf::from(&record.worktree_path);
        if !directory.exists() {
            continue;
        }
        let inside_main = verified_main.is_some_and(|main| {
            record
                .canonical_path()
                .starts_with(crate::worktree::canonical_or_self(main))
        });
        let pre_guard =
            inside_main.then(|| candidate::local_guard(runner, repo_identity, &directory));
        if pre_guard.as_ref().is_some_and(|guard| {
            matches!(
                guard.protected_code,
                Some("main_checkout" | "main_subdirectory")
            )
        }) {
            continue;
        }
        let verdict = if !context.directory_scope_allowed(&directory, allowed_scope) {
            Some("scoped provider association requires provider-aware cleanup".to_owned())
        } else {
            match pre_guard {
                Some(guard) => guard.protected_reason,
                None => candidate::local_guard(runner, repo_identity, &directory).protected_reason,
            }
        };
        let sessions = associated_sessions(records, &directory);
        let verdict = verdict.or_else(|| {
            (!sessions.is_empty()).then(|| {
                format!(
                    "an OpenCode session association points here ({}); occupancy is not probed in report mode",
                    sessions.join(", ")
                )
            })
        });
        directories.push(match verdict {
            Some(reason) => SyncDirectoryReport {
                path: record.worktree_path.clone(),
                action: "would_keep".to_owned(),
                reason: Some(reason),
            },
            None => SyncDirectoryReport {
                path: record.worktree_path.clone(),
                action: "would_clean".to_owned(),
                reason: None,
            },
        });
    }
    SyncIssueReport {
        repo_identity: repo_identity.to_owned(),
        issue,
        remote_state: remote_state.to_owned(),
        cleaned: 0,
        directories,
        warnings: Vec::new(),
    }
}

fn allowed_scope_for(
    task: Option<&crate::worktree::DirectoryTask>,
    issue: u64,
    provider_scope: Option<(&str, &str)>,
    legacy_numeric_leases: bool,
) -> Option<crate::worktree::WorktreeScope> {
    if let Some(task) = task {
        let instance = task.instance.as_deref().unwrap_or_default();
        return crate::worktree::WorktreeScope::for_task(
            task.provider.as_deref().unwrap_or_default(),
            task.project.as_deref().unwrap_or_default(),
            task.issue,
            task.task_id,
            instance,
        )
        .ok();
    }
    if legacy_numeric_leases {
        return None;
    }
    let (provider, project) = provider_scope?;
    crate::worktree::WorktreeScope::new(provider, project, issue).ok()
}

fn issue_entry(
    repo_identity: &str,
    issue: u64,
    remote_state: &str,
    outcome: AutoCleanupOutcome,
) -> (SyncIssueReport, Vec<String>) {
    match outcome {
        AutoCleanupOutcome::Noop => (
            SyncIssueReport {
                repo_identity: repo_identity.to_owned(),
                issue,
                remote_state: remote_state.to_owned(),
                cleaned: 0,
                directories: Vec::new(),
                warnings: Vec::new(),
            },
            Vec::new(),
        ),
        AutoCleanupOutcome::Cleaned {
            removed,
            kept_directories,
            removed_directories,
            ..
        } => {
            let mut seen: BTreeSet<String> = BTreeSet::new();
            let mut directories = Vec::new();
            for kept in kept_directories {
                if seen.insert(canonical_key(&kept.path)) {
                    directories.push(SyncDirectoryReport {
                        path: kept.path.clone(),
                        action: "kept".to_owned(),
                        reason: Some(kept.warning.clone()),
                    });
                }
            }
            (
                SyncIssueReport {
                    repo_identity: repo_identity.to_owned(),
                    issue,
                    remote_state: remote_state.to_owned(),
                    cleaned: removed,
                    directories,
                    warnings: Vec::new(),
                },
                removed_directories,
            )
        }
        AutoCleanupOutcome::Warning { reason } => (
            SyncIssueReport {
                repo_identity: repo_identity.to_owned(),
                issue,
                remote_state: remote_state.to_owned(),
                cleaned: 0,
                directories: Vec::new(),
                warnings: vec![reason],
            },
            Vec::new(),
        ),
    }
}

#[allow(dead_code)]
fn worktree_error(error: WorktreeError) -> PhasegentError {
    PhasegentError::request("issue sync", error.message)
}
