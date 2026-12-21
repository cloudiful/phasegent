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
    let api = production();
    for scope in scopes {
        let surviving_main = std::cell::OnceCell::new();
        let inventory = candidate::DeferredInventory {
            api: &api,
            pending: std::cell::RefCell::new(Vec::new()),
        };
        let mut tasks: BTreeMap<i64, &crate::worktree::DirectoryTask> = BTreeMap::new();
        for task in scope.records.iter().flat_map(|record| record.tasks.iter()) {
            tasks.entry(task.task_id).or_insert(task);
        }
        let mut legacy_issues = BTreeSet::new();
        for association in scope
            .records
            .iter()
            .flat_map(|record| record.legacy_issues.iter())
        {
            if let Some(reason) = legacy_association_skip_reason(
                association,
                provider.scope,
                provider.legacy_numeric_leases,
            ) {
                let dedup_key = (
                    scope.repo_identity.clone(),
                    association.issue,
                    association.provider.clone(),
                    association.project.clone(),
                    association.external_id,
                    reason.clone(),
                );
                if skipped_seen.insert(dedup_key) {
                    let reported_provider = if association.provider.is_empty() {
                        provider
                            .scope
                            .map(|(provider, _)| provider)
                            .unwrap_or("unknown")
                            .to_owned()
                    } else {
                        association.provider.clone()
                    };
                    report.skipped_associations.push(SyncSkippedAssociation {
                        repo_identity: scope.repo_identity.clone(),
                        provider: reported_provider,
                        issue: association.issue,
                        reason,
                    });
                }
            } else {
                legacy_issues.insert(association.issue);
            }
        }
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
                        None => ReadSlot::Ready(get_issue(read_issue)),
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
                let read = match slot {
                    ReadSlot::Failed(error) => return Err(error),
                    ReadSlot::Ready(read) => read,
                    ReadSlot::Handle(handle) => match handle.join() {
                        Ok(read) => read,
                        Err(payload) => std::panic::resume_unwind(payload),
                    },
                };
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
                        if all && let Some(status) = repository_redirect_status(&error) {
                            let reported_provider = candidate_provider(task, &provider);
                            let reason = crate::worktree::bounded(&format!(
                                "repository get returned HTTP {status} redirect; skipped in --all mode"
                            ));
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
                    allowed_scope_for(task, issue, provider.scope, provider.legacy_numeric_leases);
                let entry = if mode != SyncMode::Report {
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
                    let main = surviving_main.get_or_init(|| {
                        crate::lifecycle::cleanup::target::resolve_main_checkout(
                            runner,
                            &scope.repo_path,
                            &scope.repo_identity,
                        )
                    });
                    let cleanup_root = main.resolve().unwrap_or(&scope.repo_path);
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
                    report_entry(
                        runner,
                        &scope.repo_identity,
                        &scope.records,
                        issue,
                        &summary.state,
                        allowed_scope.as_ref(),
                    )
                };
                report.cleaned += entry.cleaned;
                report.kept += entry
                    .directories
                    .iter()
                    .filter(|directory| {
                        directory.action == "kept" || directory.action == "would_keep"
                    })
                    .count() as u64;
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
    Ok(report)
}

fn repository_redirect_status(error: &PhasegentError) -> Option<u16> {
    match error {
        PhasegentError::Http {
            operation, status, ..
        } if operation == "repository get" && matches!(*status, 301 | 308) => Some(*status),
        _ => None,
    }
}

fn candidate_provider(
    task: Option<&crate::worktree::DirectoryTask>,
    provider: &SyncProviderScope<'_>,
) -> String {
    if let Some(provider) = task
        .and_then(|task| task.provider.as_deref())
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
    {
        return provider.to_owned();
    }
    provider
        .scope
        .map(|(provider, _)| provider.to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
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
    issue: u64,
    remote_state: &str,
    allowed_scope: Option<&crate::worktree::WorktreeScope>,
) -> SyncIssueReport {
    let context = CleanupContext {
        identity: repo_identity.to_owned(),
        records: records.to_vec(),
    };
    let mut directories = Vec::new();
    for record in records.iter().filter(|record| record.has_issue(issue)) {
        let directory = std::path::PathBuf::from(&record.worktree_path);
        if !directory.exists() {
            continue;
        }
        let verdict = if !context.directory_scope_allowed(&directory, allowed_scope) {
            Some("scoped provider association requires provider-aware cleanup".to_owned())
        } else {
            candidate::local_guard(runner, repo_identity, &directory).protected_reason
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
) -> SyncIssueReport {
    match outcome {
        AutoCleanupOutcome::Noop => SyncIssueReport {
            repo_identity: repo_identity.to_owned(),
            issue,
            remote_state: remote_state.to_owned(),
            cleaned: 0,
            directories: Vec::new(),
            warnings: Vec::new(),
        },
        AutoCleanupOutcome::Cleaned { removed, kept } => SyncIssueReport {
            repo_identity: repo_identity.to_owned(),
            issue,
            remote_state: remote_state.to_owned(),
            cleaned: removed,
            directories: kept
                .into_iter()
                .map(|warning| SyncDirectoryReport {
                    path: warning.clone(),
                    action: "kept".to_owned(),
                    reason: Some(warning),
                })
                .collect(),
            warnings: Vec::new(),
        },
        AutoCleanupOutcome::Warning { reason } => SyncIssueReport {
            repo_identity: repo_identity.to_owned(),
            issue,
            remote_state: remote_state.to_owned(),
            cleaned: 0,
            directories: Vec::new(),
            warnings: vec![reason],
        },
    }
}

#[allow(dead_code)]
fn worktree_error(error: WorktreeError) -> PhasegentError {
    PhasegentError::request("issue sync", error.message)
}
