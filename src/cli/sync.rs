//! `issue sync` — remote/local reconciliation (issue 552 Phase 2).
//!
//! The pass answers one question per registered worktree directory: the
//! provider's issue is already closed, so is the local residue still needed?
//! Each directory of the closed issue runs the shared
//! [`crate::lifecycle::cleanup_closed_issue_worktrees`] guards (clean, never
//! the main checkout, fresh host occupancy), so the deletion rule is never
//! re-implemented here.
//!
//! Branches are never deleted, the directory registry keeps its evidence
//! until a directory is really removed, and the pass is best-effort per
//! issue: a directory a guard keeps stays on disk with the guard's reason in
//! the report.
//!
//! ## Scope and switches
//!
//! * default — the repository of the current working directory;
//! * `--all` — every repository identity recorded in the directory
//!   registry, resolved through its main checkout;
//! * `--no-clean` — report mode: the same candidates and the same guard
//!   verdicts, but nothing is written (no registry change, no removal).
//!
//! ## Failure semantics
//!
//! A remote read failure is a hard error for a direct `issue sync`
//! (non-zero exit, structured error on stderr) and a bounded stderr
//! warning for the `worktree acquire|list|prune` reconciliation pass,
//! which never blocks the subcommand it runs before.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cli::print_json;
use crate::policy::Role;
use crate::providers::ProviderKind;
use crate::worktree::{ProcessWorktreeRunner, bounded};

#[path = "sync/engine.rs"]
mod engine;
#[path = "sync/scopes.rs"]
mod scopes;
use crate::providers::IssueProvider;
pub(crate) use engine::{SyncSetup, resolve_setup, run_sync_resolved};

/// The production task resolver: a durable task's own stored instance
/// decides the endpoint, and the current role credential is used only when
/// the configured endpoint provenance matches that instance. A task on an
/// instance this role does not serve fails here, so its group keeps before
/// any request and without a token leaving the process.
struct RoleTaskProviderResolver {
    role: Role,
    context: crate::cli::provider_context::ProviderContext,
}

impl engine::TaskProviderResolver for RoleTaskProviderResolver {
    fn provider_for(
        &self,
        connection: &rusqlite::Connection,
        task_id: i64,
    ) -> Result<crate::providers::ProviderDispatcher, crate::providers::api::PhasegentError> {
        match crate::cli::task_route::pinned_provider_for_task(
            self.role,
            connection,
            task_id,
            &self.context,
        )? {
            Some((_, provider)) => Ok(provider),
            None => Err(crate::providers::api::PhasegentError::config(format!(
                "the durable task reference {task_id} has no binding"
            ))),
        }
    }
}

struct RoleLegacyProviderResolver {
    role: Role,
    context: crate::cli::provider_context::ProviderContext,
}

impl engine::LegacyProviderResolver for RoleLegacyProviderResolver {
    fn resolve_for_repo(
        &self,
        repo_path: &Path,
        recorded_provider: &str,
        recorded_project: &str,
    ) -> Result<engine::LegacyScope, crate::providers::api::PhasegentError> {
        let context = recorded_provider_context(&self.context, recorded_provider, recorded_project);
        let (scope, dispatcher) = context.resolve_for_checkout(self.role, repo_path)?;
        let legacy_numeric_leases = dispatcher.capabilities().legacy_numeric_leases;
        Ok(engine::LegacyScope {
            dispatcher,
            scope: Some((scope.provider.as_str().to_owned(), scope.project)),
            legacy_numeric_leases,
        })
    }
}

fn recorded_provider_context(
    context: &crate::cli::provider_context::ProviderContext,
    recorded_provider: &str,
    recorded_project: &str,
) -> crate::cli::provider_context::ProviderContext {
    if context.provider.is_some() || recorded_project.is_empty() {
        return context.clone();
    }
    let normalized = recorded_provider.trim().to_ascii_lowercase();
    let kind = match normalized.parse::<ProviderKind>() {
        Ok(kind) => kind,
        Err(_) => return context.clone(),
    };
    if !matches!(
        kind,
        ProviderKind::Github | ProviderKind::Gitlab | ProviderKind::Forgejo | ProviderKind::Gitea
    ) {
        return context.clone();
    }
    let mut recorded = context.clone();
    recorded.provider = Some(kind);
    recorded
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncMode {
    /// Run the guarded cleanup for the closed issue.
    Clean,
    Acquire,
    /// Classify the same candidates and write nothing.
    Report,
}

impl SyncMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Clean | Self::Acquire => "clean",
            Self::Report => "report",
        }
    }
}

/// One directory verdict of the pass. `would_*` actions belong to report
/// mode; `cleaned` / `kept` are the clean-mode outcomes.
#[derive(Debug, Serialize)]
pub(crate) struct SyncDirectoryReport {
    pub path: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SyncIssueReport {
    pub repo_identity: String,
    pub issue: u64,
    pub remote_state: String,
    pub cleaned: u64,
    pub directories: Vec<SyncDirectoryReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SyncSkippedRepo {
    pub repo_identity: String,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct SyncSkippedAssociation {
    pub repo_identity: String,
    pub provider: String,
    pub issue: u64,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct SyncReport {
    pub mode: &'static str,
    pub all: bool,
    pub checked: usize,
    pub not_closed: usize,
    pub not_found: usize,
    pub cleaned: u64,
    pub kept: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_repos: Vec<SyncSkippedRepo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_associations: Vec<SyncSkippedAssociation>,
    pub issues: Vec<SyncIssueReport>,
}

impl SyncReport {
    fn new(mode: SyncMode, all: bool) -> Self {
        Self {
            mode: mode.as_str(),
            all,
            checked: 0,
            not_closed: 0,
            not_found: 0,
            cleaned: 0,
            kept: 0,
            skipped_repos: Vec::new(),
            skipped_associations: Vec::new(),
            issues: Vec::new(),
        }
    }

    /// One bounded stderr line per issue the pass actually changed, plus
    /// the guards' own keep reasons for those issues. Issues nothing
    /// happened to stay silent so a repeated subcommand does not repeat
    /// the same warning forever.
    fn taxi_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        for issue in &self.issues {
            if issue.cleaned == 0 {
                continue;
            }
            warnings.push(bounded(&format!(
                "issue {} closed on the remote; removed {} worktree director{}",
                issue.issue,
                issue.cleaned,
                if issue.cleaned == 1 { "y" } else { "ies" }
            )));
            for directory in &issue.directories {
                if directory.action == "kept"
                    && let Some(reason) = &directory.reason
                {
                    warnings.push(bounded(reason));
                }
            }
            for warning in &issue.warnings {
                warnings.push(bounded(warning));
            }
        }
        warnings
    }
}

pub(crate) struct SyncRequest<'a> {
    pub all: bool,
    pub mode: SyncMode,
    pub cwd: &'a Path,
}

#[allow(dead_code)]
pub(crate) fn run_sync(
    provider: &crate::providers::ProviderDispatcher,
    runner: &dyn crate::worktree::WorktreeRunner,
    storage: &crate::infra::storage::Storage,
    request: SyncRequest<'_>,
) -> Result<SyncReport, crate::providers::api::PhasegentError> {
    use scopes::IntoProviderError;
    let (scopes, skipped) = scopes::resolve_scopes(runner, storage, request.all, request.cwd)
        .map_err(|error| error.into_provider_error())?;
    let provider_scope = crate::providers::index_store::provider_scope(provider)
        .ok()
        .map(|scope| (scope.source, scope.project));
    let context = crate::cli::provider_context::ProviderContext::default();
    engine::run_sync_scopes(
        &|issue| provider.get_issue(issue),
        None,
        engine::SyncProviderScope {
            scope: provider_scope
                .as_ref()
                .map(|(a, b)| (a.as_str(), b.as_str())),
            legacy_numeric_leases: provider.capabilities().legacy_numeric_leases,
            role: Role::Orchestrator,
            context: &context,
            legacy_resolver: None,
        },
        runner,
        storage,
        &scopes,
        skipped,
        request.mode,
        request.all,
    )
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_sync(
    role: Role,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    repository: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    all: bool,
    no_clean: bool,
) -> i32 {
    let caller = crate::policy::CallerContext::Agent(role);
    execute_sync_with_caller(
        caller,
        role,
        provider_kind,
        api_base,
        repository,
        project_id,
        close_status_id,
        all,
        no_clean,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_sync_with_caller(
    caller: crate::policy::CallerContext,
    role: Role,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    repository: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    all: bool,
    no_clean: bool,
) -> i32 {
    if !caller.is_orchestrator_authorized() {
        return crate::cli::worktree::permission_error(role, "issue sync");
    }
    let context = crate::cli::provider_context::ProviderContext::from_parts(
        provider_kind,
        api_base,
        repository,
        project_id,
        close_status_id,
    );
    let eager_error: Option<crate::providers::api::PhasegentError> = None;
    let provider = if all {
        None
    } else {
        match context.resolve(role) {
            Ok(provider) => Some(provider),
            Err(error) => return crate::cli::provider_error(error),
        }
    };
    let storage = match crate::infra::storage::Storage::open() {
        Ok(storage) => storage,
        Err(message) => {
            return crate::cli::structured_error(
                serde_json::json!({"kind":"storage","message":message}),
                1,
            );
        }
    };
    if let Err(message) = crate::worktree::ensure_schema(&storage) {
        return crate::cli::structured_error(
            serde_json::json!({"kind":"storage","message":message}),
            1,
        );
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mode = if no_clean {
        SyncMode::Report
    } else {
        SyncMode::Clean
    };
    let runner = ProcessWorktreeRunner::new();
    let mut setup = match resolve_setup(&runner, storage, all, &cwd) {
        Ok(setup) => setup,
        Err(error) => return crate::cli::provider_error(error),
    };
    crate::output::progress::stage("issue sync: reconciling the worktree directories");
    let provider_scope = provider
        .as_ref()
        .and_then(|provider| crate::providers::index_store::provider_scope(provider).ok())
        .map(|scope| (scope.source, scope.project));
    let task_provider = RoleTaskProviderResolver {
        role,
        context: context.clone(),
    };
    let legacy_provider = RoleLegacyProviderResolver {
        role,
        context: context.clone(),
    };
    let get_issue = |issue: u64| -> Result<
        crate::providers::IssueSummary,
        crate::providers::api::PhasegentError,
    > {
        match &provider {
            Some(provider) => provider.get_issue(issue),
            None => match &eager_error {
                Some(error) => Err(error.clone()),
                None => Err(crate::providers::api::PhasegentError::config(
                    "no provider could be resolved for issue sync",
                )),
            },
        }
    };
    match run_sync_resolved(
        &get_issue,
        Some(&task_provider),
        engine::SyncProviderScope {
            scope: provider_scope
                .as_ref()
                .map(|(a, b)| (a.as_str(), b.as_str())),
            legacy_numeric_leases: provider
                .as_ref()
                .map(|provider| provider.capabilities().legacy_numeric_leases)
                .unwrap_or(false),
            role,
            context: &context,
            legacy_resolver: if all {
                Some(&legacy_provider as &dyn engine::LegacyProviderResolver)
            } else {
                None
            },
        },
        &runner,
        &mut setup,
        mode,
        all,
    ) {
        Ok(report) => print_json(&report),
        Err(error) => crate::cli::provider_error(error),
    }
}

/// Pre-subcommand reconciliation for `worktree acquire|list|prune` (issue
/// 552 Phase 2). Never writes stdout: the caller forwards the returned
/// lines to stderr, so the subcommand's own envelope is byte-identical
/// whether or not the pass ran. `repo` is the subcommand's `--repo`
/// checkout (the current directory when it was not supplied). Returns
/// nothing when there is no local residue to reconcile, and every failure
/// is a warning instead of an error.
#[allow(dead_code)]
pub(crate) fn taxi_sync(role: Role, repo: Option<&str>) -> Vec<String> {
    taxi_sync_seeded(role, repo).0
}

#[allow(dead_code)]
pub(crate) fn taxi_sync_seeded(role: Role, repo: Option<&str>) -> (Vec<String>, Option<SyncSetup>) {
    taxi_sync_scoped(
        role,
        &crate::cli::provider_context::ProviderContext::default(),
        repo,
        &ProcessWorktreeRunner::new(),
        false,
    )
}

/// The explicit-provider taxi pass: a `--provider forgejo` worktree
/// invocation must reconcile through that same provider scope, so a
/// matching scoped group is processed and a foreign one keeps.
#[allow(clippy::too_many_arguments)]
pub(crate) fn taxi_sync_scoped(
    role: Role,
    context: &crate::cli::provider_context::ProviderContext,
    repo: Option<&str>,
    runner: &dyn crate::worktree::WorktreeRunner,
    acquire: bool,
) -> (Vec<String>, Option<SyncSetup>) {
    let storage = match crate::infra::storage::Storage::open() {
        Ok(storage) => storage,
        Err(message) => return (vec![bounded(&format!("sync skipped: {message}"))], None),
    };
    if let Err(message) = crate::worktree::ensure_schema(&storage) {
        return (vec![bounded(&format!("sync skipped: {message}"))], None);
    }
    let cwd = match repo {
        Some(raw) => PathBuf::from(raw),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    taxi_sync_in(role, context, runner, storage, &cwd, acquire, || {
        let provider = context.resolve(role)?;
        let scope = crate::providers::index_store::provider_scope(&provider)
            .ok()
            .map(|scope| (scope.source, scope.project));
        let legacy_numeric_leases = provider.capabilities().legacy_numeric_leases;
        Ok((scope, legacy_numeric_leases, move |issue| {
            provider.get_issue(issue)
        }))
    })
}

pub(crate) fn taxi_sync_in<G, R>(
    role: Role,
    context: &crate::cli::provider_context::ProviderContext,
    runner: &dyn crate::worktree::WorktreeRunner,
    storage: crate::infra::storage::Storage,
    cwd: &Path,
    acquire: bool,
    resolve_provider: R,
) -> (Vec<String>, Option<SyncSetup>)
where
    G: Fn(u64) -> Result<crate::providers::IssueSummary, crate::providers::api::PhasegentError>,
    R: FnOnce()
        -> Result<(Option<(String, String)>, bool, G), crate::providers::api::PhasegentError>,
{
    let mut setup = match resolve_setup(runner, storage, false, cwd) {
        Ok(setup) => setup,
        Err(error) => {
            let message = match error {
                crate::providers::api::PhasegentError::Request { message, .. } => message,
                other => error_json(&other),
            };
            return (vec![bounded(&format!("sync skipped: {message}"))], None);
        }
    };
    if setup.scopes.iter().all(|scope| {
        scope
            .records
            .iter()
            .all(|record| record.issue_numbers().is_empty())
    }) {
        return (Vec::new(), Some(setup));
    }
    let (provider_scope, legacy_numeric_leases, get_issue) = match resolve_provider() {
        Ok(result) => result,
        Err(error) => {
            return (
                vec![bounded(&format!("sync skipped: {}", error_json(&error)))],
                Some(setup),
            );
        }
    };
    let task_provider = RoleTaskProviderResolver {
        role,
        context: context.clone(),
    };
    let warnings = match run_sync_resolved(
        &get_issue,
        Some(&task_provider),
        engine::SyncProviderScope {
            scope: provider_scope
                .as_ref()
                .map(|(a, b)| (a.as_str(), b.as_str())),
            legacy_numeric_leases,
            role,
            context,
            legacy_resolver: None,
        },
        runner,
        &mut setup,
        if acquire {
            SyncMode::Acquire
        } else {
            SyncMode::Clean
        },
        false,
    ) {
        Ok(report) if acquire => {
            let mut warnings = report.taxi_warnings();
            warnings.extend(
                report
                    .issues
                    .iter()
                    .filter(|issue| issue.cleaned == 0)
                    .flat_map(|issue| {
                        issue
                            .warnings
                            .iter()
                            .chain(issue.directories.iter().filter_map(|d| d.reason.as_ref()))
                    })
                    .chain(report.skipped_repos.iter().map(|repo| &repo.reason))
                    .take(5)
                    .map(|reason| bounded(reason)),
            );
            warnings
        }
        Ok(report) => report.taxi_warnings(),
        Err(error) => vec![bounded(&format!("sync skipped: {}", error_json(&error)))],
    };
    (warnings, Some(setup))
}

fn error_json(error: &crate::providers::api::PhasegentError) -> String {
    error.json().to_string()
}
