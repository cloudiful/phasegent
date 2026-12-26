//! Directory half of `worktree prune`: the read-only candidate scan and the
//! removal apply.
//!
//! The unit of candidacy is a registered physical directory. A directory is
//! removed only when
//!
//! 1. the local Git guards clear it (never the main checkout, never a dirty or
//!    untracked directory, preserving the narrow verified root `.cache`
//!    exception);
//! 2. the connected shared OpenCode service reports no currently running
//!    session in it, and an unusable host answer keeps it;
//! 3. every associated task or legacy issue is confirmed closed by
//!    [`IssueStateSource`][crate::cli::issue_closure::IssueStateSource];
//! 4. the removal stage proves the directory is free of sessions it may not
//!    touch and returns the associated idle ones it may;
//! 5. `git worktree remove` (no `--force`) succeeds after a fresh re-read of
//!    the registry and guards.
//!
//! Registration alone never vetoes removal: a confirmed closed historical task
//! is removable. An associated still-open task and current host occupancy do
//! protect the directory. A proven absent directory's registration and owned
//! associations are reclaimed after a fresh check. Branches are never deleted.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cli::report_local_warnings;
use crate::infra::storage::Storage;
use crate::lifecycle::cleanup::candidate;
use crate::worktree::git::worktree_remove;
use crate::worktree::host::HostApi;
use crate::worktree::registry::{self, DirectoryRecord};
use crate::worktree::{WorktreeRunner, canonical_or_self};

use super::active_guard;
use super::timing::{self, TimingStats};
use crate::cli::issue_closure::{IssueClosure, IssueStateSource, TaskScopeRef};

#[cfg(test)]
#[path = "tests_p1.rs"]
mod tests_p1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PruneMode {
    Report,
    Remove,
}

impl PruneMode {
    pub(crate) fn is_report(self) -> bool {
        matches!(self, PruneMode::Report)
    }
}

pub(crate) struct PruneScope<'a> {
    pub identity: &'a str,
    pub repo_path: &'a Path,
    pub records: &'a [DirectoryRecord],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PruneDisposition {
    MissingDirectory,
    SkippedProtected(String),
    SkippedIssue(String),
    Removable,
}

/// A rejection that keeps a directory, together with the fixed reason code
/// the output carries. Every rejection path names one of these codes, so a
/// kept directory never falls back to an unnamed protected state.
pub(crate) struct Rejection {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl Rejection {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DirectoryCandidate {
    pub canonical_path: PathBuf,
    pub worktree_path: String,
    pub branch: String,
    pub directory_id: String,
    pub issues: Vec<u64>,
    pub sessions: Vec<String>,
    pub disposition: PruneDisposition,
    pub cache: Option<crate::worktree::cache::CacheInventory>,
    expected: DirectoryRecord,
    reason_code: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PruneAction {
    pub worktree_path: String,
    pub branch: String,
    pub directory_id: String,
    pub issues: Vec<u64>,
    pub sessions: Vec<String>,
    pub prunable: bool,
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub relocated_children: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PruneSummary {
    pub scanned: usize,
    pub removed: usize,
    pub eligible: usize,
    pub absent: usize,
    pub kept_protected: usize,
    pub kept_issue: usize,
    pub failed: usize,
    pub dry_run: bool,
    pub actions: Vec<PruneAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PruneStage {
    Verifying { candidate: usize },
    Deleting { candidate: usize },
    Applied { outcome: PruneOutcome },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PruneOutcome {
    Pruned,
    Prunable,
    Absent,
    KeptProtected,
    KeptIssue,
    Failed,
    Noop,
}

fn classify_outcome(action: &PruneAction) -> PruneOutcome {
    match action.result.as_str() {
        "pruned" => PruneOutcome::Pruned,
        "prunable" => PruneOutcome::Prunable,
        "absent" => PruneOutcome::Absent,
        "skipped_protected" => PruneOutcome::KeptProtected,
        "skipped_issue" => PruneOutcome::KeptIssue,
        "failed" => PruneOutcome::Failed,
        _ => PruneOutcome::Noop,
    }
}

fn scan_with_paths(
    runner: &dyn WorktreeRunner,
    api: &dyn HostApi,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    snapshot: &std::cell::OnceCell<Result<active_guard::RunningSnapshot, String>>,
    absent_only: bool,
    attestations: &super::LegacyAttestations,
) -> Vec<DirectoryCandidate> {
    let mut candidates: Vec<DirectoryCandidate> = scope
        .records
        .iter()
        .filter_map(|record| {
            let path = Path::new(&record.worktree_path);
            let attested = attestations.contains_key(&record.directory_id);
            // The main checkout is excluded only after the absence probe: a
            // proven absent main registration is a stale row that may be
            // reclaimed, while a main checkout that exists — or whose state
            // cannot be proven — is never a candidate.
            match path_absent(path) {
                Ok(true) if attested => Some(attested_missing_candidate(record)),
                Ok(true) => Some(classify_absent_only(record)),
                Ok(false) => {
                    if same_path(path, scope.repo_path) {
                        None
                    } else if absent_only {
                        Some(unavailable_repository_candidate(record))
                    } else {
                        Some(classify(
                            runner,
                            api,
                            scope,
                            source,
                            record,
                            snapshot,
                            attestations,
                        ))
                    }
                }
                Err(reason) => {
                    if same_path(path, scope.repo_path) {
                        None
                    } else {
                        Some(probe_error_candidate(record, reason))
                    }
                }
            }
        })
        .collect();
    // A path inside the main checkout is not a removal candidate at all: it is
    // excluded from the candidate and kept totals exactly like the main
    // checkout root itself.
    candidates.retain(|candidate| {
        !matches!(
            candidate.reason_code,
            Some("main_checkout") | Some("main_subdirectory")
        )
    });
    candidates.sort_by(|a, b| a.canonical_path.cmp(&b.canonical_path));
    candidates
}

/// A registration whose directory exists while the repository root is
/// unavailable: the directory stays, and the reason says why.
fn unavailable_repository_candidate(record: &DirectoryRecord) -> DirectoryCandidate {
    let mut candidate = classify_absent_only(record);
    candidate.reason_code = Some("repository_unavailable");
    candidate.disposition = PruneDisposition::SkippedProtected(
        "repository checkout is unavailable; existing directory retained".to_owned(),
    );
    candidate
}

fn attested_missing_candidate(record: &DirectoryRecord) -> DirectoryCandidate {
    let mut candidate = classify_absent_only(record);
    candidate.reason_code = Some("legacy_attestation_missing");
    candidate.disposition = PruneDisposition::SkippedProtected(
        "a missing directory cannot satisfy a legacy retirement attestation; an existing verified linked clean directory is required".to_owned(),
    );
    candidate
}

/// A registration whose path could not be inspected. It is never absent and
/// never removed.
fn probe_error_candidate(record: &DirectoryRecord, reason: String) -> DirectoryCandidate {
    let mut candidate = classify_absent_only(record);
    candidate.reason_code = Some("path_probe_error");
    candidate.disposition = PruneDisposition::SkippedProtected(reason);
    candidate
}

fn classify_absent_only(record: &DirectoryRecord) -> DirectoryCandidate {
    DirectoryCandidate {
        canonical_path: PathBuf::from(&record.worktree_path),
        worktree_path: record.worktree_path.clone(),
        branch: record.branch.clone(),
        directory_id: record.directory_id.clone(),
        issues: record.issue_numbers(),
        sessions: record.sessions.clone(),
        disposition: PruneDisposition::MissingDirectory,
        cache: None,
        expected: record.clone(),
        reason_code: None,
    }
}

/// The outcome of the local half of a classification.
enum LocalClassification {
    /// The local guards clear the directory; the host and closure evidence
    /// may still decide it.
    Eligible(DirectoryCandidate),
    /// A local guard keeps the directory.
    Kept(DirectoryCandidate),
}

/// The local, Git-only half of a classification: the path probe, the
/// main-checkout exclusion, and the local Git guards. It reads neither the
/// host nor the provider.
fn classify_local(
    runner: &dyn WorktreeRunner,
    scope: &PruneScope<'_>,
    record: &DirectoryRecord,
) -> LocalClassification {
    let canonical = canonical_or_self(Path::new(&record.worktree_path));
    let mut candidate = DirectoryCandidate {
        canonical_path: canonical.clone(),
        worktree_path: record.worktree_path.clone(),
        branch: record.branch.clone(),
        directory_id: record.directory_id.clone(),
        issues: record.issue_numbers(),
        sessions: record.sessions.clone(),
        disposition: PruneDisposition::SkippedProtected(String::new()),
        cache: None,
        expected: record.clone(),
        reason_code: None,
    };
    match path_absent(Path::new(&record.worktree_path)) {
        Ok(true) => {
            candidate.disposition = PruneDisposition::MissingDirectory;
            return LocalClassification::Kept(candidate);
        }
        Ok(false) => {}
        Err(reason) => {
            candidate.reason_code = Some("path_probe_error");
            candidate.disposition = PruneDisposition::SkippedProtected(reason);
            return LocalClassification::Kept(candidate);
        }
    }
    if same_path(&canonical, scope.repo_path) {
        candidate.reason_code = Some("main_checkout");
        candidate.disposition =
            PruneDisposition::SkippedProtected("the main checkout is never removed".to_owned());
        return LocalClassification::Kept(candidate);
    }
    match local_guard(runner, scope.identity, &canonical) {
        Err((code, reason)) => {
            candidate.reason_code = Some(code);
            candidate.disposition = PruneDisposition::SkippedProtected(reason);
            LocalClassification::Kept(candidate)
        }
        Ok(cache) => {
            candidate.cache = cache;
            LocalClassification::Eligible(candidate)
        }
    }
}

/// The scan's full classification: the local guards, the shared running
/// occupancy prefilter, and the closure evidence, in that order.
fn classify(
    runner: &dyn WorktreeRunner,
    api: &dyn HostApi,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    record: &DirectoryRecord,
    snapshot: &std::cell::OnceCell<Result<active_guard::RunningSnapshot, String>>,
    attestations: &super::LegacyAttestations,
) -> DirectoryCandidate {
    let mut candidate = match classify_local(runner, scope, record) {
        LocalClassification::Kept(candidate) => return candidate,
        LocalClassification::Eligible(candidate) => candidate,
    };
    let occupancy = match snapshot.get_or_init(|| active_guard::RunningSnapshot::capture(api)) {
        Err(_) => Some((
            "host_lookup_error",
            "running-session lookup failed".to_owned(),
        )),
        Ok(snapshot) => snapshot
            .keep_reason(&candidate.canonical_path)
            .map(|reason| ("running_session", reason)),
    };
    if let Some((code, reason)) = occupancy {
        candidate.reason_code = Some(code);
        candidate.disposition = PruneDisposition::SkippedProtected(reason);
        return candidate;
    }
    apply_closure(
        &mut candidate,
        scope,
        source,
        record,
        attestations
            .get(&record.directory_id)
            .map(std::vec::Vec::as_slice),
    );
    candidate
}

/// The local and closure classification without the scan's occupancy
/// prefilter.
///
/// The post-move verification uses it: the mandatory fresh family
/// verification that follows reads the current running state itself, so an
/// earlier snapshot here would only repeat that read. The local guards and
/// the closure evidence are unchanged.
fn classify_local_closure(
    runner: &dyn WorktreeRunner,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    record: &DirectoryRecord,
    attestations: &super::LegacyAttestations,
) -> DirectoryCandidate {
    let mut candidate = match classify_local(runner, scope, record) {
        LocalClassification::Kept(candidate) => return candidate,
        LocalClassification::Eligible(candidate) => candidate,
    };
    apply_closure(
        &mut candidate,
        scope,
        source,
        record,
        attestations
            .get(&record.directory_id)
            .map(std::vec::Vec::as_slice),
    );
    candidate
}

/// The closure evidence for one candidate, applied to its classification.
fn apply_closure(
    candidate: &mut DirectoryCandidate,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    record: &DirectoryRecord,
    retirement: Option<&[u64]>,
) {
    match closure_of(source, scope, record, retirement) {
        IssueClosure::Closed => candidate.disposition = PruneDisposition::Removable,
        IssueClosure::Keep(_) => unreachable!("closure lookup failures are normalized"),
        IssueClosure::LookupFailure(category) => {
            candidate.reason_code = Some(category.code());
            candidate.disposition = PruneDisposition::SkippedIssue(category.hint().to_owned());
        }
        IssueClosure::Open(reason) => {
            candidate.reason_code = Some("issue_open");
            candidate.disposition = PruneDisposition::SkippedIssue(reason);
        }
        IssueClosure::Unattributed(reason) => {
            candidate.reason_code = Some("unattributed_legacy");
            candidate.disposition = PruneDisposition::SkippedIssue(reason);
        }
    }
}

pub(super) use crate::worktree::probe::path_absent;

fn same_path(left: &Path, right: &Path) -> bool {
    canonical_or_self(left) == canonical_or_self(right)
}

/// The shared local Git guards: a checkout root, never the main checkout or a
/// path nested in any checkout, and clean. The narrow root `.cache` exception
/// is carried forward as the inventory the removal stage must still match.
fn local_guard(
    runner: &dyn WorktreeRunner,
    identity: &str,
    directory: &Path,
) -> Result<Option<crate::worktree::cache::CacheInventory>, (&'static str, String)> {
    let guard = candidate::local_guard(runner, identity, directory);
    match guard.protected_reason {
        Some(reason) => Err((guard.protected_code.unwrap_or("probe_error"), reason)),
        None => Ok(guard.cache),
    }
}

/// The closure evidence for one candidate.
///
/// The first task or legacy issue that is not provably closed decides the
/// candidate, so a later association is never read once an earlier one keeps
/// the directory. Every association is still read when all of them are
/// closed: only then is the candidate eligible.
fn closure_of(
    source: &dyn IssueStateSource,
    scope: &PruneScope<'_>,
    record: &DirectoryRecord,
    retirement: Option<&[u64]>,
) -> IssueClosure {
    if let Some(expected) = retirement {
        return retirement_closure(record, expected);
    }
    if record.issue_numbers().is_empty() {
        return IssueClosure::Unattributed(
            "the directory has no associated issue to prove closed; inspect worktree probe and branch history before establishing ownership".to_owned(),
        );
    }
    for task in &record.tasks {
        let instance = task.instance.as_deref().unwrap_or_default();
        if instance.is_empty() || task.provider.is_none() || task.project.is_none() {
            return IssueClosure::Unattributed(format!(
                "issue {} durable task identity is incomplete",
                task.issue
            ));
        }
        let verdict = source.own_task_closure(
            scope.repo_path,
            TaskScopeRef {
                task_id: task.task_id,
                provider: task.provider.as_deref().unwrap_or_default(),
                project: task.project.as_deref().unwrap_or_default(),
                instance,
            },
            task.issue,
        );
        if !verdict.is_closed() {
            return verdict.safe_lookup_failure();
        }
    }
    for issue in &record.legacy_issues {
        let verdict = if issue.provider.is_empty()
            || issue.project.is_empty()
            || issue.external_id == 0
        {
            // No recorded provenance: the invocation's default or explicit
            // provider is not historical ownership, so keep before any read.
            IssueClosure::Unattributed(format!(
                "issue {} has no corroborated provider/project/instance provenance; verify the original task and repository before retrying",
                issue.issue
            ))
        } else {
            match crate::worktree::WorktreeScope::new(
                &issue.provider,
                &issue.project,
                issue.external_id,
            ) {
                Ok(worktree_scope) => {
                    source.scoped_closure(scope.repo_path, issue.issue, Some(&worktree_scope))
                }
                Err(_) => IssueClosure::Unattributed(format!(
                    "issue {} legacy scope evidence is not canonical",
                    issue.issue
                )),
            }
        };
        if !verdict.is_closed() {
            return verdict.safe_lookup_failure();
        }
    }
    IssueClosure::Closed
}

pub(super) fn retirement_closure(record: &DirectoryRecord, expected: &[u64]) -> IssueClosure {
    if !record.tasks.is_empty() {
        return IssueClosure::Unattributed(
            "the directory has durable task associations; a bare legacy retirement attestation cannot override them"
                .to_owned(),
        );
    }
    if record.legacy_issues.is_empty() {
        return IssueClosure::Unattributed(
            "the directory has no bare legacy associations to retire".to_owned(),
        );
    }
    if record.legacy_issues.iter().any(|issue| {
        !issue.provider.is_empty() || !issue.project.is_empty() || issue.external_id != 0
    }) {
        return IssueClosure::Unattributed(
            "the directory has scoped legacy associations; a bare legacy retirement attestation cannot override them"
                .to_owned(),
        );
    }
    let mut actual: Vec<u64> = record
        .legacy_issues
        .iter()
        .map(|issue| issue.issue)
        .collect();
    actual.sort_unstable();
    actual.dedup();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    if expected.is_empty() || actual != expected {
        return IssueClosure::Unattributed(
            "the directory's bare legacy issue set does not match the retirement attestation"
                .to_owned(),
        );
    }
    IssueClosure::Closed
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn prune_pass(
    storage: &Storage,
    runner: &dyn WorktreeRunner,
    scan_api: &dyn HostApi,
    fresh_api: &dyn HostApi,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    mode: PruneMode,
    stages: &dyn Fn(PruneStage),
) -> PruneSummary {
    prune_pass_with_snapshot(
        storage,
        runner,
        scan_api,
        fresh_api,
        scope,
        source,
        mode,
        stages,
        &std::cell::OnceCell::new(),
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prune_pass_with_snapshot(
    storage: &Storage,
    runner: &dyn WorktreeRunner,
    scan_api: &dyn HostApi,
    fresh_api: &dyn HostApi,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    mode: PruneMode,
    stages: &dyn Fn(PruneStage),
    snapshot: &std::cell::OnceCell<Result<active_guard::RunningSnapshot, String>>,
    absent_only: bool,
) -> PruneSummary {
    let attestations = super::LegacyAttestations::new();
    prune_pass_with_snapshot_timed(
        storage,
        runner,
        scan_api,
        fresh_api,
        scope,
        source,
        mode,
        stages,
        snapshot,
        absent_only,
        &TimingStats::new(),
        &attestations,
    )
}

/// The prune pass with the invocation's own timing sink.
#[allow(clippy::too_many_arguments)]
pub(super) fn prune_pass_with_snapshot_timed(
    storage: &Storage,
    runner: &dyn WorktreeRunner,
    scan_api: &dyn HostApi,
    fresh_api: &dyn HostApi,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    mode: PruneMode,
    stages: &dyn Fn(PruneStage),
    snapshot: &std::cell::OnceCell<Result<active_guard::RunningSnapshot, String>>,
    absent_only: bool,
    timing: &TimingStats,
    attestations: &super::LegacyAttestations,
) -> PruneSummary {
    // One per-repository operation lock covers the whole removal pass: fresh
    // checks, Git mutation, and the short registry transactions share it.
    // A preview and every other read path create no lock file.
    let _lock = if mode.is_report() {
        None
    } else {
        match crate::worktree::operation_lock::acquire(scope.identity) {
            Ok(lock) => Some(lock),
            Err(error) => {
                // The lock refused every reclamation in this pass, so an
                // absent main registration is reported as kept with the lock
                // reason instead of as a reclaimed absence.
                let actions = scope
                    .records
                    .iter()
                    .filter(|record| {
                        !same_path(Path::new(&record.worktree_path), scope.repo_path)
                            || path_absent(Path::new(&record.worktree_path)).unwrap_or(false)
                    })
                    .map(|record| PruneAction {
                        worktree_path: record.worktree_path.clone(),
                        branch: record.branch.clone(),
                        directory_id: record.directory_id.clone(),
                        issues: record.issue_numbers(),
                        sessions: record.sessions.clone(),
                        prunable: false,
                        result: "skipped_protected".to_owned(),
                        message: Some(error.message.clone()),
                        reason_code: Some("operation_lock"),
                        relocated_children: Vec::new(),
                    })
                    .collect::<Vec<_>>();
                let total = actions.len();
                return summarize(actions, total, mode);
            }
        }
    };
    let candidates = timing.measure_stage(timing::SCAN, || {
        scan_with_paths(
            runner,
            scan_api,
            scope,
            source,
            snapshot,
            absent_only,
            attestations,
        )
    });
    let total = candidates.len();
    let mut actions: Vec<PruneAction> = Vec::with_capacity(total);
    for (index, candidate) in candidates.iter().enumerate() {
        stages(PruneStage::Verifying {
            candidate: index + 1,
        });
        // The candidate ordinal is a number: the log says which candidate of
        // the run it is looking at, never where that candidate lives.
        timing.set_candidate(index as u64 + 1);
        let action = apply_candidate(
            storage,
            runner,
            fresh_api,
            scope,
            source,
            candidate,
            mode,
            stages,
            index + 1,
            timing,
            attestations,
        );
        timing.candidate_result(diag_outcome(&action.result), action.reason_code);
        timing.clear_candidate();
        stages(PruneStage::Applied {
            outcome: classify_outcome(&action),
        });
        actions.push(action);
    }
    summarize(actions, total, mode)
}

/// The categorical outcome of one candidate. Only the fixed outcome codes
/// reach the diagnostic log; a result outside the vocabulary is reported as
/// the neutral `ok` code instead of being echoed.
fn diag_outcome(result: &str) -> &'static str {
    match result {
        "pruned" => "pruned",
        "prunable" => "prunable",
        "absent" => "absent",
        "skipped_protected" => "skipped_protected",
        "skipped_issue" => "skipped_issue",
        "failed" => "failed",
        _ => "ok",
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_candidate(
    storage: &Storage,
    runner: &dyn WorktreeRunner,
    api: &dyn HostApi,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    candidate: &DirectoryCandidate,
    mode: PruneMode,
    stages: &dyn Fn(PruneStage),
    candidate_index: usize,
    timing: &TimingStats,
    attestations: &super::LegacyAttestations,
) -> PruneAction {
    let mut action = PruneAction {
        worktree_path: candidate.worktree_path.clone(),
        branch: candidate.branch.clone(),
        directory_id: candidate.directory_id.clone(),
        issues: candidate.issues.clone(),
        sessions: candidate.sessions.clone(),
        prunable: false,
        result: "noop".to_owned(),
        message: None,
        reason_code: candidate.reason_code,
        relocated_children: Vec::new(),
    };
    match &candidate.disposition {
        PruneDisposition::SkippedProtected(reason) => {
            action.result = "skipped_protected".to_owned();
            action.message = Some(reason.clone());
        }
        PruneDisposition::SkippedIssue(reason) => {
            action.result = "skipped_issue".to_owned();
            action.message = Some(reason.clone());
        }
        PruneDisposition::MissingDirectory => {
            action.result = "absent".to_owned();
            if mode.is_report() {
                action.message =
                    Some("dry-run: would reclaim absent directory registration".to_owned());
            } else {
                let check = timing.measure_stage(timing::CACHE_DELETE_RECLAIM, || {
                    registry::load_records(storage, Some(scope.identity))
                        .map_err(|_| {
                            Rejection::new(
                                "registry_read_failed",
                                "could not re-read the directory registry",
                            )
                        })
                        .and_then(|records| {
                            if !records.iter().any(|record| record == &candidate.expected) {
                                return Err(Rejection::new(
                                    "registration_changed",
                                    "directory registration changed after the scan",
                                ));
                            }
                            if !path_absent(Path::new(&candidate.worktree_path))
                                .map_err(|reason| Rejection::new("path_probe_error", reason))?
                            {
                                return Err(Rejection::new(
                                    "path_reappeared",
                                    "directory path reappeared after the scan",
                                ));
                            }
                            registry::remove_directory(
                                storage,
                                scope.identity,
                                &candidate.directory_id,
                            )
                            .map_err(|_| {
                                Rejection::new(
                                    "registry_cleanup_failed",
                                    "directory registration cleanup failed",
                                )
                            })
                            .and_then(|removed| {
                                if removed == 1 {
                                    Ok(())
                                } else {
                                    Err(Rejection::new(
                                        "registry_record_missing",
                                        "directory registration disappeared",
                                    ))
                                }
                            })
                        })
                });
                match check {
                    Ok(()) => {
                        action.message = Some("absent directory registration reclaimed".to_owned())
                    }
                    Err(rejection) => {
                        action.result = "skipped_protected".to_owned();
                        action.reason_code = Some(rejection.code);
                        action.message = Some(rejection.message);
                    }
                }
            }
        }
        PruneDisposition::Removable => {
            if mode.is_report() {
                action.prunable = true;
                action.result = "prunable".to_owned();
                action.message = Some(
                    "dry-run: would call git worktree remove without moving sessions".to_owned(),
                );
                return action;
            }
            let verify = |destructive: bool| {
                timing.measure_stage(timing::VERIFICATION, || {
                    let cache = recheck(storage, runner, scope, source, candidate, attestations)?;
                    if destructive {
                        verify_running(api, candidate)?;
                    }
                    Ok::<_, Rejection>(cache)
                })
            };
            let prepare = || {
                if verify(candidate.cache.is_some())? != candidate.cache {
                    return Err(Rejection::new(
                        "cache_changed",
                        "the root .cache inventory changed before cleanup",
                    ));
                }
                let removed_cache = timing
                    .measure_stage(timing::CACHE_DELETE_RECLAIM, || {
                        crate::worktree::cache::clear_cache_only(
                            runner,
                            Path::new(&candidate.worktree_path),
                            candidate.cache.as_ref(),
                        )
                    })
                    .map_err(|reason| {
                        Rejection::new(
                            if candidate.cache.is_some() {
                                "cache_cleanup_failed"
                            } else {
                                "cleanliness_probe_failed"
                            },
                            reason,
                        )
                    })?;
                if verify(true)?.is_some() {
                    return Err(Rejection::new(
                        "cache_reappeared",
                        "a root .cache appeared before worktree removal",
                    ));
                }
                Ok(removed_cache)
            };
            match prepare() {
                Err(rejection) => {
                    action.result = "skipped_protected".to_owned();
                    action.reason_code = Some(rejection.code);
                    action.message = Some(format!("kept on re-check: {}", rejection.message));
                }
                Ok(removed_cache) => {
                    stages(PruneStage::Deleting {
                        candidate: candidate_index,
                    });
                    apply_removal(
                        storage,
                        runner,
                        scope,
                        candidate,
                        &mut action,
                        timing,
                        removed_cache,
                    );
                }
            }
        }
    }
    action
}

fn verify_running(api: &dyn HostApi, candidate: &DirectoryCandidate) -> Result<(), Rejection> {
    let snapshot = active_guard::RunningSnapshot::capture(api)
        .map_err(|_| Rejection::new("host_lookup_error", "running-session lookup failed"))?;
    if let Some(reason) = snapshot.keep_reason(&candidate.canonical_path) {
        return Err(Rejection::new("running_session", reason));
    }
    Ok(())
}

fn recheck(
    storage: &Storage,
    runner: &dyn WorktreeRunner,
    scope: &PruneScope<'_>,
    source: &dyn IssueStateSource,
    candidate: &DirectoryCandidate,
    attestations: &super::LegacyAttestations,
) -> Result<Option<crate::worktree::cache::CacheInventory>, Rejection> {
    let fresh = registry::load_records(storage, Some(scope.identity)).map_err(|error| {
        Rejection::new(
            "registry_read_failed",
            format!(
                "could not re-read the directory registry: {}",
                error.message
            ),
        )
    })?;
    if canonical_or_self(Path::new(&candidate.worktree_path)) != candidate.canonical_path {
        return Err(Rejection::new(
            "path_changed",
            "the directory path changed its target",
        ));
    }
    let fresh_scope = PruneScope {
        identity: scope.identity,
        repo_path: scope.repo_path,
        records: &fresh,
    };
    let fresh_record = fresh
        .iter()
        .find(|record| record.directory_id == candidate.directory_id)
        .ok_or_else(|| {
            Rejection::new(
                "registry_record_missing",
                "the candidate's registry record is gone",
            )
        })?;
    if fresh_record != &candidate.expected {
        return Err(Rejection::new(
            "registration_changed",
            "directory registration changed after the scan",
        ));
    }
    source.invalidate(scope.repo_path, &fresh_record.issue_numbers());
    let classified =
        classify_local_closure(runner, &fresh_scope, source, fresh_record, attestations);
    if let PruneDisposition::Removable = classified.disposition {
        Ok(classified.cache)
    } else {
        Err(classification_rejection(&classified))
    }
}

/// The rejection a classification carries: its own reason code, or the
/// unnamed protected state when it has none.
fn classification_rejection(classified: &DirectoryCandidate) -> Rejection {
    let code = match classified.reason_code {
        Some(code) => code,
        None => match classified.disposition {
            PruneDisposition::MissingDirectory => "directory_vanished",
            _ => "other_protected",
        },
    };
    Rejection::new(code, recheck_reason(&classified.disposition))
}

fn recheck_reason(disposition: &PruneDisposition) -> String {
    match disposition {
        PruneDisposition::Removable => String::new(),
        PruneDisposition::SkippedProtected(reason) | PruneDisposition::SkippedIssue(reason) => {
            reason.clone()
        }
        PruneDisposition::MissingDirectory => "the directory vanished".to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_removal(
    storage: &Storage,
    runner: &dyn WorktreeRunner,
    scope: &PruneScope<'_>,
    candidate: &DirectoryCandidate,
    action: &mut PruneAction,
    timing: &TimingStats,
    removed_cache: Option<usize>,
) {
    let worktree_path = PathBuf::from(&candidate.worktree_path);
    // The removal belongs to the reclamation stage: the Git worktree removal
    // and the registry row removal are measured with the cache clearance,
    // including the calls that fail.
    let removal = timing.measure_stage(timing::CACHE_DELETE_RECLAIM, || {
        worktree_remove(runner, scope.repo_path, &worktree_path)
    });
    match removal {
        Ok(()) => {
            let cleanup = timing.measure_stage(timing::CACHE_DELETE_RECLAIM, || {
                registry::remove_directory(storage, scope.identity, &candidate.directory_id)
            });
            match cleanup {
                Ok(_) => {
                    action.prunable = true;
                    action.result = "pruned".to_owned();
                    action.message = Some(match removed_cache {
                        Some(count) => format!(
                            "removed cache-only .cache ({count} entries); git worktree remove succeeded"
                        ),
                        None => "git worktree remove succeeded".to_owned(),
                    });
                }
                Err(error) => {
                    action.prunable = true;
                    action.result = "failed".to_owned();
                    action.reason_code = Some("registry_cleanup_failed");
                    action.message = Some(format!(
                        "worktree removed but registry cleanup failed: {}",
                        error.message
                    ));
                }
            }
        }
        Err(error) => {
            report_local_warnings(
                "worktree prune",
                Some(format!(
                    "git worktree remove failed for {}: {}",
                    worktree_path.display(),
                    error.message
                )),
            );
            action.result = "failed".to_owned();
            action.reason_code = Some("worktree_remove_failed");
            action.message = Some(format!("worktree_remove error: {}", error.message));
        }
    }
}

fn summarize(actions: Vec<PruneAction>, scanned: usize, mode: PruneMode) -> PruneSummary {
    let mut summary = PruneSummary {
        scanned,
        removed: 0,
        eligible: 0,
        absent: 0,
        kept_protected: 0,
        kept_issue: 0,
        failed: 0,
        dry_run: mode.is_report(),
        actions: Vec::with_capacity(actions.len()),
    };
    for action in actions {
        match classify_outcome(&action) {
            PruneOutcome::Pruned => summary.removed += 1,
            PruneOutcome::Prunable => summary.eligible += 1,
            PruneOutcome::Absent => summary.absent += 1,
            PruneOutcome::KeptProtected => summary.kept_protected += 1,
            PruneOutcome::KeptIssue => summary.kept_issue += 1,
            PruneOutcome::Failed => summary.failed += 1,
            PruneOutcome::Noop => {}
        }
        summary.actions.push(action);
    }
    summary
}
