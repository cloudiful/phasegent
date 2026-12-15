use crate::command::TimerCommand;
use crate::infra::storage::{Storage, TimerRun, TimerStatusFilter};
use crate::policy::{CallerContext, Role};
use crate::providers::ProviderKind;
use crate::providers::api::PhasegentError;
use serde::Serialize;

/// JSON returned by `timer start` and `timer finish`. The run fields are
/// flattened so callers do not need to know the storage implementation just
/// to pass the result to the orchestrator prompt.
#[derive(Debug, Serialize)]
pub(crate) struct TimerOutput {
    #[serde(flatten)]
    pub run: TimerRun,
    pub created: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_warning: Option<String>,
}

/// JSON returned by `timer list`, `timer get` and timer recovery. List rows
/// use the shared page envelope; single-run commands keep their run envelope.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum TimerListOutput {
    Paged(crate::pagination::Paged<TimerRun>),
    /// `Box<TimerRun>` keeps the enum small enough to avoid the
    /// `large_enum_variant` clippy lint while keeping the on-the-wire
    /// shape identical for `list` callers.
    Single {
        run: Box<TimerRun>,
    },
    Many {
        runs: Vec<TimerRun>,
        count: usize,
    },
}

/// Execute a timer command. The command is orchestrator-authorized
/// (Operator shares it); executor/reviewer phases are recorded by the
/// future prompt integration and are not direct callers of this CLI.
#[allow(dead_code)]
pub(crate) fn execute(
    role_value: Option<Role>,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: TimerCommand,
) -> Result<TimerOutput, PhasegentError> {
    let caller = CallerContext::from_role(role_value);
    execute_with_caller(
        caller,
        provider_kind,
        api_base,
        project_id,
        close_status_id,
        command,
    )
}

pub(crate) fn execute_with_caller(
    caller: CallerContext,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: TimerCommand,
) -> Result<TimerOutput, PhasegentError> {
    let _role = timer_orchestrator_caller(caller, "timer")?;
    // The provider-kind gate lives in the start/finish helpers: a durable
    // task pins its own provider, so the default selection only decides an
    // unbound legacy operation.
    match command {
        TimerCommand::Start {
            issue,
            phase,
            agent_role,
            attempt,
            run_id,
            owner_session_id,
            owner_call_id,
        } => super::start::execute_start_with_caller(
            caller,
            provider_kind,
            issue,
            &phase,
            agent_role,
            attempt,
            run_id.as_deref(),
            &crate::infra::storage::TimerRunOwner {
                session_id: owner_session_id,
                call_id: owner_call_id,
            },
        ),
        TimerCommand::Finish { run_id, result } => super::finish::execute_finish_with_caller(
            caller,
            provider_kind,
            api_base,
            project_id,
            close_status_id,
            &run_id,
            &result,
        ),
        // `list` / `get` / `recover` flow through `execute_recovery`;
        // the CLI dispatcher keeps the two paths separated so this branch
        // is unreachable in practice but kept as a defensive error.
        TimerCommand::List { .. } | TimerCommand::Get { .. } | TimerCommand::Recover { .. } => {
            Err(PhasegentError::config(
                "timer list/get/recover must be routed through execute_recovery",
            ))
        }
    }
}

/// Execute a `timer list` / `timer get` / `timer recover` command. These
/// three surfaces never take a `--provider`; the storage layer is the
/// source of truth and the provider only matters for `finish` /
/// `recover` projection.
#[allow(dead_code)]
pub(crate) fn execute_recovery(
    role_value: Option<Role>,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: TimerCommand,
) -> Result<TimerListOutput, PhasegentError> {
    let caller = CallerContext::from_role(role_value);
    execute_recovery_with_caller(
        caller,
        provider_kind,
        api_base,
        project_id,
        close_status_id,
        command,
    )
}

pub(crate) fn execute_recovery_with_caller(
    caller: CallerContext,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: TimerCommand,
) -> Result<TimerListOutput, PhasegentError> {
    let _role = timer_orchestrator_caller(caller, "timer")?;
    match command {
        TimerCommand::List {
            status,
            limit,
            page,
        } => {
            let filter = TimerStatusFilter::parse(&status).map_err(PhasegentError::config)?;
            let storage = Storage::open().map_err(timer_storage_error("timer list"))?;
            if let Some(page) = page {
                return storage
                    .page_timer_runs(filter, page)
                    .map(TimerListOutput::Paged)
                    .map_err(timer_storage_error("timer list"));
            }
            let runs = storage
                .list_timer_runs(filter, limit)
                .map_err(timer_storage_error("timer list"))?;
            let count = runs.len();
            let total = storage
                .count_timer_runs(filter)
                .map_err(timer_storage_error("timer list"))?;
            crate::cli::report_local_warnings(
                "timer list",
                crate::pagination::truncation_warning(total, count),
            );
            Ok(TimerListOutput::Many { runs, count })
        }
        TimerCommand::Get { run_id } => {
            let storage = Storage::open().map_err(timer_storage_error("timer get"))?;
            let run = storage
                .load_timer_run(&run_id)
                .map_err(timer_storage_error("timer get"))?
                .ok_or_else(|| {
                    PhasegentError::config(format!("timer run '{run_id}' was not found"))
                })?;
            Ok(TimerListOutput::Single { run: Box::new(run) })
        }
        TimerCommand::Recover { run_id } => {
            // The current-repository task route is decided strictly
            // read-only before the ledger is opened, migrated or mutated, so
            // a bound Forgejo or GitLab task never reaches the transition or the
            // projection even when the configured default is Redmine or
            // Local. Only a legacy operation keeps the selected-provider
            // unsupported-provider refusal.
            let route = super::recover::admit_recovery(&run_id)?;
            if route.as_ref().is_none_or(|route| route.is_legacy()) {
                reject_unsupported_timer(_role, provider_kind)?;
            }
            let storage = Storage::open().map_err(timer_storage_error("timer recover"))?;
            super::recover::handle_recover_with_caller(
                caller,
                storage,
                &run_id,
                provider_kind,
                api_base,
                project_id,
                close_status_id,
            )
        }
        // `start` and `finish` are dispatched through the main entry point;
        // `execute_recovery` is its own surface for the read-only and
        // recovery commands.
        TimerCommand::Start { .. } | TimerCommand::Finish { .. } => Err(PhasegentError::config(
            "timer list/get/recover do not accept start or finish",
        )),
    }
}

pub(crate) fn reject_unsupported_timer(
    role: Role,
    provider_kind: Option<ProviderKind>,
) -> Result<(), PhasegentError> {
    match crate::providers::config::resolve_kind(role, provider_kind)? {
        ProviderKind::Forgejo => Err(PhasegentError::not_supported("forgejo", "time tracking")),
        ProviderKind::Gitea => Err(PhasegentError::not_supported("gitea", "time tracking")),
        ProviderKind::Jira => Err(PhasegentError::not_supported("jira", "time tracking")),
        ProviderKind::Linear => Err(PhasegentError::not_supported("linear", "time tracking")),
        ProviderKind::Github => Err(PhasegentError::not_supported("github", "time tracking")),
        ProviderKind::Gitlab => Err(PhasegentError::not_supported("gitlab", "time tracking")),
        _ => Ok(()),
    }
}

pub(crate) fn timer_orchestrator_caller(
    caller: CallerContext,
    operation: &str,
) -> Result<Role, PhasegentError> {
    // Single canonical mapping reusing the central accessors: orchestrator
    // authorization first, then the central credential role. Operator shares
    // the orchestrator lifecycle authority through the central admin
    // credential and is never collapsed to an Admin agent.
    if !caller.is_orchestrator_authorized() {
        if caller.is_managed_without_role() {
            return Err(PhasegentError::config(crate::cli::managed_denial_message(
                operation,
            )));
        }
        return Err(PhasegentError::config(format!(
            "{operation} is orchestrator-only"
        )));
    }
    caller
        .credential_role()
        .ok_or_else(|| PhasegentError::config(crate::cli::managed_denial_message(operation)))
}

pub(crate) fn timer_storage_error<'a>(
    operation: &'static str,
) -> impl FnOnce(String) -> PhasegentError + 'a {
    move |message| PhasegentError::request(operation, message)
}
