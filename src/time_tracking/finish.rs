use crate::infra::storage::{Storage, TIMER_SYNC_SYNCED, TIMER_SYNC_UNCONFIRMED, TimerRun};
use crate::policy::{CallerContext, Role};
use crate::providers::api::PhasegentError;
use crate::providers::config::resolve_kind;
use crate::providers::{ProviderKind, RedmineConfig, RedmineProvider};

use super::dispatch::TimerOutput;
use super::util::{bounded_error_message, generate_projection_token, now_epoch_seconds};

pub(crate) fn timer_orchestrator_caller(
    caller: CallerContext,
    operation: &str,
) -> Result<Option<Role>, PhasegentError> {
    // Reuse the canonical dispatch mapping (central authority and credential
    // accessors) so start/finish cannot drift; explicit agent and managed
    // errors are preserved verbatim.
    super::dispatch::timer_orchestrator_caller(caller, operation).map(Some)
}

fn timer_storage_error<'a>(operation: &'static str) -> impl FnOnce(String) -> PhasegentError + 'a {
    move |message| PhasegentError::request(operation, message)
}

/// The issue number of an existing run, read strictly read-only.
///
/// The ledger row is read only to obtain the number the admission guard
/// needs: the read never creates the database, runs a migration, or writes
/// a row.
fn read_only_run_issue(run_id: &str) -> Result<Option<u64>, PhasegentError> {
    let storage = Storage::open_existing_read_only().map_err(PhasegentError::config)?;
    let Some(storage) = storage else {
        return Ok(None);
    };
    if !storage
        .table_exists("execution_timer_runs")
        .map_err(PhasegentError::config)?
    {
        return Ok(None);
    }
    Ok(storage
        .load_timer_run(run_id)
        .map_err(timer_storage_error("timer finish"))?
        .map(|run| run.issue))
}

/// The projection target of one timer route.
///
/// A bound Redmine task pins its own instance and project, a bound Local
/// task keeps the run local with no remote target, and the legacy route
/// keeps the caller's selection. Finish and recover share this mapping so
/// the two projection entries cannot drift.
pub(crate) fn projection_target(
    route: Option<&crate::cli::task_route::TimerTaskRoute>,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
) -> (Option<ProviderKind>, Option<String>, Option<String>) {
    match route {
        Some(crate::cli::task_route::TimerTaskRoute::Redmine { instance, project }) => (
            Some(ProviderKind::Redmine),
            Some(instance.clone()),
            Some(project.clone()),
        ),
        Some(crate::cli::task_route::TimerTaskRoute::Local) => {
            (Some(ProviderKind::Local), None, None)
        }
        _ => (
            provider_kind,
            api_base.map(str::to_owned),
            project_id.map(str::to_owned),
        ),
    }
}

#[allow(dead_code)]
pub(crate) fn execute_finish(
    role_value: Option<Role>,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    run_id: &str,
    result: &str,
) -> Result<TimerOutput, PhasegentError> {
    let caller = CallerContext::from_role(role_value);
    execute_finish_with_caller(
        caller,
        provider_kind,
        api_base,
        project_id,
        close_status_id,
        run_id,
        result,
    )
}

pub(crate) fn execute_finish_with_caller(
    caller: CallerContext,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    run_id: &str,
    result: &str,
) -> Result<TimerOutput, PhasegentError> {
    let credential = timer_orchestrator_caller(caller, "timer finish")?
        .expect("authorized timer caller has a credential");

    // The run row is read strictly read-only, only to learn the issue
    // number the admission guard needs. No schema migration and no ledger
    // write happens before the guard runs.
    let route = match read_only_run_issue(run_id)? {
        Some(issue) => Some(crate::cli::task_route::resolve_timer_route(issue)?),
        None => None,
    };
    // An unbound legacy operation still follows the selected provider, so
    // the Forgejo or GitLab time-tracking refusal applies there. A durable task pins
    // its own provider and is never blocked by a changed default.
    if !matches!(
        route,
        Some(crate::cli::task_route::TimerTaskRoute::Redmine { .. })
            | Some(crate::cli::task_route::TimerTaskRoute::Local)
    ) {
        super::dispatch::reject_unsupported_timer(credential, provider_kind)?;
    }

    // This local transition precedes credential lookup and network requests.
    // A failed projection is recoverable by
    // retrying the same run id.
    let storage = Storage::open().map_err(timer_storage_error("timer finish"))?;
    // A bound Redmine task pins the projection to its own instance and
    // project, so the remote time entry never lands on the default
    // endpoint of another instance. A bound Local task keeps the ledger
    // local: there is no remote fallback projection.
    let (provider_kind, api_base, project_id) =
        projection_target(route.as_ref(), provider_kind, api_base, project_id);
    let api_base = api_base.as_deref();
    let project_id = project_id.as_deref();
    let finished_at = now_epoch_seconds();
    let mut run = storage
        .finish_timer_run(run_id, result, finished_at)
        .map_err(timer_storage_error("timer finish"))?;

    // Redmine uses the numeric time-entry id as the durable idempotency
    // key, so the row must carry a non-null id before the projection is
    // skipped.
    let already_projected = run.sync_status == TIMER_SYNC_SYNCED && run.time_entry_id.is_some();
    if already_projected {
        return Ok(TimerOutput {
            run,
            created: false,
            sync_warning: None,
        });
    }

    // Caller-bound lease token: only the holder may transition
    // pending/failed/unconfirmed -> projecting and later finalize the
    // projection. A second concurrent finish that loads a terminal
    // `projecting` row without the token must not be treated as owning
    // the claim.
    let token = generate_projection_token();
    let projection = match project_run_with_credential(
        credential,
        &storage,
        &mut run,
        provider_kind,
        api_base,
        project_id,
        close_status_id,
        &token,
    ) {
        Ok(()) => run,
        Err(error) => {
            let message = bounded_error_message(&error.to_string());
            // Owner-bound failure: only the lease holder may mark
            // projecting->failed. A caller that did not acquire ownership
            // must NOT destroy the live owner's ability to finalize.
            // The unconditional fallback was a race: between the
            // `load_timer_run` liveness check and the `mark_timer_sync`
            // write a concurrent caller could claim the row, and the
            // unconditional mark would clobber the new holder's
            // `projecting` state. If we never acquired the lease we leave
            // the row alone; it already carries the durable
            // `pending`/`failed`/`unconfirmed` state from
            // `finish_timer_run` locally before any provider attempt, so
            // the structured error is the only observable signal of the
            // projection failure. The next retry with the same run id
            // reuses the marker-based reconciliation before any POST. If
            // the user explicitly passed `--result FAILED` the row is
            // already at `sync_status='failed'`; otherwise it stays at
            // `pending` so a future retry can still attempt projection.
            let _ = storage.mark_timer_sync_with_token(
                run_id,
                &token,
                run.activity_id,
                run.time_entry_id,
                crate::infra::storage::TIMER_SYNC_FAILED,
                Some(&message),
            );
            return Err(error);
        }
    };
    let sync_warning = (projection.sync_status == TIMER_SYNC_UNCONFIRMED).then(|| {
        "Redmine accepted the Time Entry without returning an id; retry reconciliation before creating another entry".to_owned()
    });
    // The timer JSON remains the success signal; notifications are
    // manual-only via `notify send`.
    Ok(TimerOutput {
        run: projection,
        created: false,
        sync_warning,
    })
}

#[allow(dead_code)]
pub(crate) fn project_run(
    storage: &Storage,
    run: &mut TimerRun,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    token: &str,
) -> Result<(), PhasegentError> {
    // Legacy orchestrator-only entry preserved for direct callers that
    // already selected the orchestrator role; context-aware callers use
    // `project_run_with_credential` with the central credential role
    // (Admin for Operator).
    project_run_with_credential(
        Role::Orchestrator,
        storage,
        run,
        provider_kind,
        api_base,
        project_id,
        close_status_id,
        token,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn project_run_with_credential(
    credential: Role,
    storage: &Storage,
    run: &mut TimerRun,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    token: &str,
) -> Result<(), PhasegentError> {
    let resolved = resolve_kind(credential, provider_kind)?;
    match resolved {
        ProviderKind::Redmine => {
            let provider = redmine_provider_for_finish_with_credential(
                credential,
                Some(resolved),
                api_base,
                project_id,
                close_status_id,
            )?;
            super::projection_redmine::project_run_with_provider(storage, run, &provider, token)
        }
        // Local keeps the timer ledger in `Storage` and has no remote
        // time-entry projection, so the finish transition above is the
        // whole record. The projection arm is a no-op: the run keeps the
        // sync_status `finish_timer_run` set ('failed' for a FAILED
        // result, 'pending' otherwise) and nothing is POSTed anywhere.
        ProviderKind::Local => Ok(()),
        ProviderKind::Forgejo => Err(PhasegentError::not_supported("forgejo", "time tracking")),
        ProviderKind::Gitea => Err(PhasegentError::not_supported("gitea", "time tracking")),
        ProviderKind::Jira => Err(PhasegentError::not_supported("jira", "time tracking")),
        ProviderKind::Linear => Err(PhasegentError::not_supported("linear", "time tracking")),
        ProviderKind::Github => Err(PhasegentError::not_supported("github", "time tracking")),
        ProviderKind::Gitlab => Err(PhasegentError::not_supported("gitlab", "time tracking")),
    }
}

#[allow(dead_code)]
fn require_redmine_provider(
    provider_kind: Option<ProviderKind>,
    operation: &str,
) -> Result<(), PhasegentError> {
    require_redmine_provider_with_credential(Role::Orchestrator, provider_kind, operation)
}

fn require_redmine_provider_with_credential(
    credential: Role,
    provider_kind: Option<ProviderKind>,
    operation: &str,
) -> Result<(), PhasegentError> {
    let resolved_provider = resolve_kind(credential, provider_kind)?;
    if resolved_provider != ProviderKind::Redmine {
        return Err(PhasegentError::not_supported(
            resolved_provider.as_str(),
            operation,
        ));
    }
    Ok(())
}

#[allow(dead_code)]
fn redmine_provider_for_finish(
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
) -> Result<RedmineProvider, PhasegentError> {
    redmine_provider_for_finish_with_credential(
        Role::Orchestrator,
        provider_kind,
        api_base,
        project_id,
        close_status_id,
    )
}

fn redmine_provider_for_finish_with_credential(
    credential: Role,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
) -> Result<RedmineProvider, PhasegentError> {
    // Provider and API-base arguments are resolved here, after the local
    // finish transition, so no remote call can occur before durable state.
    // The caller has already passed the central credential role (Admin for
    // Operator, Orchestrator for the orchestrator agent).
    require_redmine_provider_with_credential(credential, provider_kind, "timer finish")?;
    let config = RedmineConfig::resolve(credential, api_base, project_id, close_status_id)?;
    RedmineProvider::for_role(credential, config)
}

/// Internal entry point used by the lifecycle auto-accounting path.
/// Unlike [`execute_finish`] it skips the orchestrator-role check,
/// the provider-kind gating, and the projection call. The lifecycle
/// path opens and closes runs purely as a local bookkeeping
/// transition: the operator still drives `timer finish` / `timer
/// recover` when they want a real Redmine Time Entry POST. The result
/// is hard-coded to `DONE` because the
/// orchestrator's status set/advance path always represents a
/// successful transition; a failed transition already returned an
/// error before reaching this helper.
pub(crate) fn auto_finish_run(run_id: &str) -> Result<(), String> {
    // Admission before any ledger write: the run's issue number is read
    // strictly read-only, only to decide whether the run may be closed.
    if let Some(issue) = read_only_run_issue(run_id)
        .map_err(|error| format!("auto timer finish refused: {error}"))?
    {
        crate::cli::task_route::resolve_timer_route(issue)
            .map_err(|error| format!("auto timer finish refused: {error}"))?;
    }
    let storage = Storage::open().map_err(|error| format!("auto finish storage: {error}"))?;
    let finished_at = now_epoch_seconds();
    let _ = storage
        .finish_timer_run(run_id, "DONE", finished_at)
        .map_err(|error| format!("auto finish: {error}"))?;
    Ok(())
}
