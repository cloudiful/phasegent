use crate::auth;
use crate::command::{self, Command, IssueCommand};
use crate::infra::storage::Storage;
use crate::output::context::OutputMode;
use crate::policy::{CallerContext, Capability, Role};
use crate::providers::api::PhasegentError;
use crate::providers::config::resolve_kind;
use crate::providers::{ProviderDispatcher, ProviderKind, RedmineConfig};
use serde::Serialize;

pub(crate) mod branch;
mod comment;
pub(crate) mod config_upgrade;
pub(crate) mod doctor;
mod help;
mod hooks;
pub(crate) mod integration_warning;
pub(crate) mod issue;
pub(crate) mod issue_branches;
pub(crate) mod issue_closure;
mod logs;
pub(crate) mod migrate_config;
mod notify;
pub(crate) mod plugin;
mod project;
mod project_resolution;
pub(crate) mod provider_context;
mod record;
mod relation;
mod scope_guard;
mod skill;
mod status;
pub(crate) mod task_route;
mod version;
mod workflow;
mod workflow_all_projects;
pub(crate) mod worktree;

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn run(args: impl IntoIterator<Item = String>) -> i32 {
    let args = args.into_iter().collect::<Vec<_>>();
    // The presentation scope is installed before the parse, so a parser or
    // permission failure already renders in the requested format.
    let options = command::prescan_presentation(&args);
    let _scope = crate::output::context::install(&options, command::caller_from_env().ok());
    match command::parse_outcome(&args) {
        Ok(command::ParseOutcome::Invocation(invocation)) => execute(*invocation),
        Ok(command::ParseOutcome::Permission { role, operation }) => {
            permission_denial(role, operation)
        }
        Err(message) => {
            // The denial is reported unchanged; the freshness warning only
            // adds a note next to it.
            if command::is_managed_without_role_denial(&message) {
                integration_warning::warn_for_denied_command();
            }
            usage_error(&message)
        }
    }
}

/// Open the operator's platform-standard SQLite database. CLI entry
/// points that touch [`Storage`] use this helper so the structured
/// error path stays uniform: callers receive the same error string
/// whether the directory could not be resolved or the schema could
/// not be initialised.
fn open_storage() -> Result<Storage, String> {
    Storage::open()
}

fn verified_pi(caller: CallerContext) -> bool {
    matches!(caller, CallerContext::Agent(_))
        && std::env::var_os(crate::policy::PI_SESSION_ENV).is_some()
}

fn pi_read_allowed(invocation: &command::Invocation) -> bool {
    if matches!(invocation.command, Command::Help(_) | Command::Version) {
        return true;
    }
    if invocation.caller != CallerContext::Agent(Role::Orchestrator)
        || invocation.provider.is_some()
        || invocation.api_base.is_some()
        || invocation.repository.is_some()
        || invocation.project_id.is_some()
        || invocation.close_status_id.is_some()
        || invocation.close_status_name.is_some()
    {
        return false;
    }
    const MAX_SAFE: u64 = (1 << 53) - 1;
    match &invocation.command {
        Command::Issue(IssueCommand::Get { number }) => (1..=MAX_SAFE).contains(number),
        Command::Comment(command::CommentCommand::List {
            issue,
            page: Some(page),
        })
        | Command::Record(command::RecordCommand::List {
            issue,
            page: Some(page),
            kind: None,
            phase: None,
            recon: None,
        }) => (1..=MAX_SAFE).contains(issue) && page.page() as u64 <= MAX_SAFE,
        _ => false,
    }
}

fn execute(invocation: crate::command::Invocation) -> i32 {
    // The parsed command refines the scoped presentation: the authoritative
    // options, the human view, and the command label.
    crate::output::context::apply(&invocation.output, invocation.caller);
    crate::output::context::update(|context| {
        context.view = crate::output::context::view_for(&invocation.command);
        context.label = crate::output::context::label_for(&invocation.command).to_owned();
    });
    if verified_pi(invocation.caller) && !pi_read_allowed(&invocation) {
        return structured_error(
            serde_json::json!({
                "kind": "permission",
                "message": "Pi grants only dedicated issue, comment and record reads without provider overrides"
            }),
            3,
        );
    }
    // The freshness warning runs before any business or configuration work
    // and never changes the command outcome.
    integration_warning::warn_unless_suppressed(&invocation.command);
    // The progress surface starts only for the command groups that may take
    // a while. The credential, the stdin, the help, and the version surfaces
    // never animate, and the guard clears the ticker when the command ends.
    let context = crate::output::context::current_or_default();
    let _progress = if shows_progress(&invocation.command) {
        Some(crate::output::progress::ProgressGuard::start(
            &context,
            &context.label,
        ))
    } else {
        None
    };
    let provider_invocation = provider_context::ProviderContext::from_invocation(&invocation);
    if command::prepare_at_admission(&invocation)
        && let Err(code) = prepare_config()
    {
        return code;
    }
    match invocation.command {
        Command::Help(topic) => {
            help::print_help(invocation.role, invocation.provider, topic);
            0
        }
        Command::Version => {
            println!("phasegent {VERSION}");
            0
        }
        Command::AuthSetup {
            read_stdin,
            provider: auth_provider,
            api_base: auth_base,
            repository: auth_repository,
            close_status_id: auth_close_status_id,
            target_role,
        } => {
            // Provisioning is a human-operator surface. A verified agent or a
            // managed session without a role is rejected before any secret or
            // storage access, even when it tries to choose a target row.
            let role =
                match operator_supply_scope(invocation.caller, target_role, "admin auth setup") {
                    Ok(target) => target.unwrap_or(Role::Admin),
                    Err(code) => return code,
                };
            if let Err(code) = prepare_config() {
                return code;
            }
            let requested_provider = auth_provider.or(invocation.provider);
            let provider = match resolve_kind(role, requested_provider) {
                Ok(provider) => provider,
                Err(error) => return provider_error(error),
            };
            if provider == ProviderKind::Jira
                && let Err(error) = provider_invocation.validate_jira()
            {
                return provider_error(error);
            }
            if provider == ProviderKind::Linear
                && let Err(error) = provider_invocation.validate_linear()
            {
                return provider_error(error);
            }
            match auth::setup_provider(
                role,
                provider.as_str(),
                auth::SetupOptions {
                    read_stdin,
                    api_base: auth_base.or(invocation.api_base),
                    repository: auth_repository.or(invocation.repository),
                    close_status_id: auth_close_status_id.or(invocation.close_status_id),
                },
            ) {
                Ok(value) => print_json(&value),
                Err(message) => {
                    structured_error(serde_json::json!({"kind":"auth", "message":message}), 2)
                }
            }
        }
        Command::Doctor => doctor::execute_doctor(),
        Command::ConfigShow => {
            // The CLI re-uses `invocation.role` so a verified agent role
            // gets a single-role view, and `phasegent config show` (no
            // role) returns the global snapshot. The configuration file
            // is the only source; the business database stays closed.
            let result = crate::config::show_json(invocation.role);
            match result {
                Ok(value) => print_json(&value),
                Err(message) => {
                    structured_error(serde_json::json!({"kind":"config", "message":message}), 1)
                }
            }
        }
        Command::ConfigSet {
            setting,
            value,
            stdin,
            target_role,
        } => {
            let write_role =
                match operator_supply_scope(invocation.caller, target_role, "admin config set") {
                    Ok(role) => role,
                    Err(code) => return code,
                };
            if let Err(code) = prepare_config() {
                return code;
            }
            let result = crate::config::set_json(write_role, &setting, value.as_deref(), stdin);
            match result {
                Ok(outcome) => print_json(&outcome),
                Err(message) => {
                    structured_error(serde_json::json!({"kind":"config", "message":message}), 1)
                }
            }
        }
        Command::ConfigClear {
            setting,
            target_role,
        } => {
            let write_role =
                match operator_supply_scope(invocation.caller, target_role, "admin config clear") {
                    Ok(role) => role,
                    Err(code) => return code,
                };
            if let Err(code) = prepare_config() {
                return code;
            }
            let result = crate::config::clear_json(write_role, &setting);
            match result {
                Ok(outcome) => print_json(&outcome),
                Err(message) => {
                    structured_error(serde_json::json!({"kind":"config", "message":message}), 1)
                }
            }
        }
        Command::ConfigProviderGet => {
            let result = crate::config::provider_get();
            match result {
                Ok(value) => print_json(&value),
                Err(message) => {
                    structured_error(serde_json::json!({"kind":"config", "message":message}), 1)
                }
            }
        }
        Command::ConfigProviderSet { value } => {
            if let Err(code) =
                operator_supply_scope(invocation.caller, None, "admin config provider set")
            {
                return code;
            }
            if let Err(code) = prepare_config() {
                return code;
            }
            let result = crate::config::provider_set(value.as_str());
            match result {
                Ok(outcome) => print_json(&outcome),
                Err(message) => {
                    structured_error(serde_json::json!({"kind":"config", "message":message}), 1)
                }
            }
        }
        Command::ConfigProviderClear => {
            if let Err(code) =
                operator_supply_scope(invocation.caller, None, "admin config provider clear")
            {
                return code;
            }
            if let Err(code) = prepare_config() {
                return code;
            }
            let result = crate::config::provider_clear();
            match result {
                Ok(value) => print_json(&value),
                Err(message) => {
                    structured_error(serde_json::json!({"kind":"config", "message":message}), 1)
                }
            }
        }
        Command::ConfigMigrate {
            from_sqlite,
            from_toml,
        } => migrate_config::execute_migrate(&from_sqlite, from_toml.as_deref()),
        Command::ConfigUpgrade => config_upgrade::execute_config_upgrade(),
        // Local branch context commands resolve their durable link
        // scope locally (no provider construction, no network); a flow
        // with no resolvable scope fails closed instead of writing.
        // `issue branches N` is the read-only reverse lookup across all
        // scopes in this repository (no provider, no writes).
        Command::Issue(IssueCommand::StatusBranch)
            if invocation.provider == Some(ProviderKind::Jira)
                || invocation.credential_role().is_some_and(|role| {
                    matches!(
                        resolve_kind(role, invocation.provider),
                        Ok(ProviderKind::Jira)
                    )
                }) =>
        {
            let Some(role) = invocation.credential_role() else {
                return managed_denial("issue status");
            };
            let mut context = provider_invocation;
            context.provider = Some(ProviderKind::Jira);
            if let Err(error) = context.validate(role) {
                return provider_error(error);
            }
            branch::execute_branch_context_scoped(Some(role), &context, IssueCommand::StatusBranch)
        }
        Command::Issue(IssueCommand::Branches { number, page }) => {
            issue_branches::execute_branches_page(number, page)
        }
        Command::Issue(ref command @ IssueCommand::Bind { ref issue_ids })
            if invocation
                .provider
                .is_some_and(|kind| kind != ProviderKind::Local) =>
        {
            if let Some(error) = branch::permission_denial(invocation.caller.role(), command) {
                return structured_error(error, 3);
            }
            branch::bind::execute_bind(
                invocation.caller.credential_role(),
                &provider_invocation,
                issue_ids,
            )
        }
        Command::Issue(
            command @ (IssueCommand::Bind { .. }
            | IssueCommand::Unbind { .. }
            | IssueCommand::StatusBranch),
        ) => branch::execute_branch_context_scoped(invocation.role, &provider_invocation, command),
        Command::Issue(command) => issue::execute_issue_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.project_id.as_deref(),
            invocation.close_status_id.as_deref(),
            command,
        ),
        Command::Comment(command) => comment::execute_comment_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.project_id.as_deref(),
            invocation.close_status_id.as_deref(),
            command,
        ),
        Command::Record(command) => record::execute_record_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.project_id.as_deref(),
            invocation.close_status_id.as_deref(),
            command,
        ),
        Command::Project(command) => project::execute_project_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.project_id.as_deref(),
            invocation.close_status_id.as_deref(),
            command,
        ),
        Command::Status(command) => status::execute_status_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.project_id.as_deref(),
            invocation.close_status_id.as_deref(),
            command,
        ),
        Command::VersionCommand(command) => version::execute_version_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.project_id.as_deref(),
            invocation.close_status_id.as_deref(),
            command,
        ),
        Command::Workflow(command) => workflow::execute_workflow_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.close_status_id.as_deref(),
            invocation.close_status_name.as_deref(),
            invocation.project_id.as_deref(),
            command,
        ),
        Command::Relation(command) => relation::execute_relation_with_caller(
            invocation.caller,
            invocation.provider,
            invocation.api_base.as_deref(),
            invocation.repository.as_deref(),
            invocation.project_id.as_deref(),
            invocation.close_status_id.as_deref(),
            command,
        ),
        Command::Timer(command) => match &command {
            command::TimerCommand::Start { .. } | command::TimerCommand::Finish { .. } => {
                crate::time_tracking::execute_with_caller(
                    invocation.caller,
                    invocation.provider,
                    invocation.api_base.as_deref(),
                    invocation.project_id.as_deref(),
                    invocation.close_status_id.as_deref(),
                    command,
                )
                .map_or_else(crate::cli::provider_error, |output| print_json(&output))
            }
            command::TimerCommand::List { .. }
            | command::TimerCommand::Get { .. }
            | command::TimerCommand::Recover { .. } => {
                crate::time_tracking::execute_recovery_with_caller(
                    invocation.caller,
                    invocation.provider,
                    invocation.api_base.as_deref(),
                    invocation.project_id.as_deref(),
                    invocation.close_status_id.as_deref(),
                    command,
                )
                .map_or_else(crate::cli::provider_error, |output| print_json(&output))
            }
        },
        Command::Hooks(command) => hooks::execute_hooks(command),
        Command::Plugin(command) => plugin::execute_plugin(command),
        Command::Skill(command) => skill::execute_skill(command),
        Command::Notify(command) => notify::execute_notify_with_caller(invocation.caller, command),
        Command::Worktree(command) => {
            worktree::execute_worktree_scoped(invocation.caller, &provider_invocation, command)
        }
        Command::Logs(command) => logs::execute_logs(&command),
    }
}

pub(crate) fn prepare_config() -> Result<(), i32> {
    match crate::config_upgrade::prepare() {
        Ok(crate::config_upgrade::Preparation::Upgraded(path)) => {
            crate::output::progress::clear();
            eprintln!(
                "configuration upgraded; backup: {}",
                serde_json::to_string(&path).unwrap_or_default()
            );
            Ok(())
        }
        Ok(
            crate::config_upgrade::Preparation::Missing
            | crate::config_upgrade::Preparation::Current,
        ) => Ok(()),
        Err(message) => Err(structured_error(
            serde_json::json!({"kind":"config", "message":message}),
            1,
        )),
    }
}

/// The command groups that show a progress surface: the provider requests and
/// the local worktree and sync operations. The help, the version, the
/// credential and stdin surfaces, the read-only local checks, and the
/// notification surface never animate.
fn shows_progress(command: &Command) -> bool {
    use crate::command::WorktreeCommand;
    match command {
        Command::Issue(IssueCommand::Snapshot { .. }) => false,
        Command::Issue(_)
        | Command::Comment(_)
        | Command::Record(_)
        | Command::Project(_)
        | Command::Status(_)
        | Command::VersionCommand(_)
        | Command::Workflow(_)
        | Command::Relation(_)
        | Command::Timer(_) => true,
        Command::Worktree(
            WorktreeCommand::Acquire { .. }
            | WorktreeCommand::List { .. }
            | WorktreeCommand::Prune { .. },
        ) => true,
        Command::Help(_)
        | Command::Version
        | Command::AuthSetup { .. }
        | Command::ConfigShow
        | Command::ConfigSet { .. }
        | Command::ConfigClear { .. }
        | Command::ConfigProviderGet
        | Command::ConfigProviderSet { .. }
        | Command::ConfigProviderClear
        | Command::ConfigMigrate { .. }
        | Command::ConfigUpgrade
        | Command::Hooks(_)
        | Command::Plugin(_)
        | Command::Skill(_)
        | Command::Notify(_)
        | Command::Logs(_)
        | Command::Doctor
        | Command::Worktree(_) => false,
    }
}

/// Emits bounded lifecycle warnings on stderr so stdout JSON stays compatible
/// with the plain provider output shape.
pub(crate) fn report_local_warnings(operation: &str, warnings: Option<String>) {
    let Some(reason) = warnings else {
        return;
    };
    let context = crate::output::context::current_or_default();
    // The ticker is cleared before the warning so the two never overlap.
    crate::output::progress::clear();
    match context.effective_mode() {
        OutputMode::Json => eprintln!(
            "{}",
            serde_json::json!({
                "warning": {
                    "operation": operation,
                    "message": reason,
                }
            })
        ),
        OutputMode::Text => eprintln!(
            "{}",
            crate::output::render::render_diagnostic(
                "warning",
                &serde_json::json!({"operation": operation, "message": reason}),
                context.stderr_color,
            )
        ),
    }
}

pub(crate) fn provider_for(
    role: Role,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    repository: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
) -> Result<ProviderDispatcher, PhasegentError> {
    // An unknown provider name errors here, before any provider is built.
    match resolve_kind(role, provider_kind)? {
        ProviderKind::Redmine => {
            let config = RedmineConfig::resolve(role, api_base, project_id, close_status_id)?;
            ProviderDispatcher::redmine(role, config)
        }
        ProviderKind::Forgejo => {
            if project_id.is_some() || close_status_id.is_some() {
                return Err(PhasegentError::config(
                    "Forgejo does not support --project-id or --close-status-id",
                ));
            }
            let config =
                crate::providers::forgejo::ForgejoConfig::resolve(role, api_base, repository)?;
            ProviderDispatcher::forgejo(role, config)
        }
        ProviderKind::Gitea => {
            if project_id.is_some() || close_status_id.is_some() {
                return Err(PhasegentError::config(
                    "Gitea does not support --project-id or --close-status-id",
                ));
            }
            let config = crate::providers::gitea::GiteaConfig::resolve(role, api_base, repository)?;
            ProviderDispatcher::gitea(role, config)
        }
        ProviderKind::Jira => {
            crate::providers::jira::validate_options(
                api_base,
                repository,
                project_id,
                close_status_id,
            )?;
            ProviderDispatcher::jira(role, crate::providers::jira::JiraConfig::resolve(role)?)
        }
        ProviderKind::Linear => {
            crate::providers::linear::validate_options(
                api_base,
                repository,
                project_id,
                close_status_id,
            )?;
            ProviderDispatcher::linear(role, crate::providers::linear::LinearConfig::resolve(role)?)
        }
        ProviderKind::Github => {
            if project_id.is_some() || close_status_id.is_some() {
                return Err(PhasegentError::config(
                    "GitHub does not support --project-id or --close-status-id",
                ));
            }
            let config =
                crate::providers::github::GithubConfig::resolve(role, api_base, repository)?;
            ProviderDispatcher::github(role, config)
        }
        ProviderKind::Gitlab => {
            if project_id.is_some() || close_status_id.is_some() {
                return Err(PhasegentError::config(
                    "GitLab does not support --project-id or --close-status-id",
                ));
            }
            let config =
                crate::providers::gitlab::GitlabConfig::resolve(role, api_base, repository)?;
            ProviderDispatcher::gitlab(role, config)
        }
        // Local needs no credentials or remote config: open the
        // independent SQLite store directly. Auth stays passwordless.
        ProviderKind::Local => {
            let _ = repository;
            crate::providers::local::LocalProvider::open().map(ProviderDispatcher::local)
        }
    }
}

#[allow(dead_code)]
pub(crate) fn required_role(role: Option<Role>) -> Role {
    role.expect("operation parsing requires a role")
}

/// Human-only provisioning scope. `--target-role` selects the storage row,
/// never the caller identity; a verified agent or a managed session without a
/// role is refused here, before any secret or storage access. `None` keeps the
/// existing default (Admin for credential writes, the config layer's central
/// resolver for settings).
fn operator_supply_scope(
    caller: CallerContext,
    target_role: Option<Role>,
    operation: &str,
) -> Result<Option<Role>, i32> {
    match caller {
        CallerContext::Operator => Ok(target_role),
        CallerContext::Agent(role) => Err(permission_denial(role, operation)),
        CallerContext::ManagedWithoutRole => Err(managed_denial(operation)),
    }
}

/// Fail-closed denial for a managed session without a verified role
/// attempting a business/permissioned command. Fires before any credential,
/// provider, or side effect; utility commands never reach here.
///
/// The wording keeps the established "managed session requires a role"
/// prefix; the hint names the verified host context instead of the legacy
/// self-selected role variable, which no longer grants an identity.
pub(crate) fn managed_denial(operation: &str) -> i32 {
    structured_error(
        serde_json::json!({
            "kind":"permission",
            "operation":operation,
            "message":managed_denial_message(operation)
        }),
        3,
    )
}

/// Fail-closed denial for a managed session without a role at the config
/// layer (which returns strings, not exit codes).
pub(crate) fn managed_denial_message(operation: &str) -> String {
    let mut message = format!(
        "managed session requires a role for {operation}; the host did not verify this session"
    );
    if let Some(reason) = crate::host_context::last_denial() {
        message.push_str(&format!(" ({reason})"));
    }
    message
}

pub(crate) fn permission_error(role: Role, capability: Capability) -> i32 {
    structured_error(
        serde_json::json!({
            "kind":"permission",
            "role":role.as_str(),
            "operation":capability.operation(),
            "message":format!("role '{}' is not allowed to perform {}", role, capability.operation())
        }),
        3,
    )
}

/// Structured denial for a command the parser registry rejected. Emits the
/// same `permission` envelope and exit code as the execution-layer gate so the
/// failure point moves earlier without changing the observable contract.
fn permission_denial(role: Role, operation: &str) -> i32 {
    structured_error(
        serde_json::json!({
            "kind":"permission",
            "role":role.as_str(),
            "operation":operation,
            "message":command::permission_message(role, operation),
        }),
        3,
    )
}

pub(crate) fn print_result<T: Serialize>(result: Result<T, PhasegentError>) -> i32 {
    match result {
        Ok(value) => print_json(&value),
        Err(error) => provider_error(error),
    }
}

/// The central success emitter. The call signature stays the compatibility
/// adapter every command uses; the scoped context decides whether the result
/// reaches stdout as the stable JSON document or as readable text.
pub(crate) fn print_json<T: Serialize>(value: &T) -> i32 {
    let context = crate::output::context::current_or_default();
    // The ticker is cleared before the result so the document never overlaps
    // the progress line.
    crate::output::progress::clear();
    match context.effective_mode() {
        OutputMode::Json => match serde_json::to_string(value) {
            Ok(value) => {
                println!("{value}");
                0
            }
            Err(error) => encode_error(&error),
        },
        OutputMode::Text => match serde_json::to_value(value) {
            Ok(value) => {
                println!("{}", crate::output::render::render_value(&value, &context));
                0
            }
            Err(error) => encode_error(&error),
        },
    }
}

fn encode_error(error: &serde_json::Error) -> i32 {
    structured_error(
        serde_json::json!({"kind":"encode", "message":error.to_string()}),
        1,
    )
}

pub(crate) fn provider_error(error: PhasegentError) -> i32 {
    structured_error(error.json(), 1)
}

pub(crate) fn usage_error(message: &str) -> i32 {
    structured_error(serde_json::json!({"kind":"argument", "message":message}), 2)
}

/// The central failure emitter. The JSON envelope is unchanged; the text
/// rendering is a readable diagnostic label with the same operation and
/// message.
pub(crate) fn structured_error(error: serde_json::Value, code: i32) -> i32 {
    let context = crate::output::context::current_or_default();
    // The ticker is cleared before the diagnostic so the two never overlap.
    crate::output::progress::clear();
    match context.effective_mode() {
        OutputMode::Json => eprintln!("{}", serde_json::json!({"error":error})),
        OutputMode::Text => eprintln!(
            "{}",
            crate::output::render::render_diagnostic("error", &error, context.stderr_color)
        ),
    }
    code
}
