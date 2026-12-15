use crate::command::VersionCommand;
use crate::policy::{CallerContext, Capability, Role};
use crate::providers::api::PhasegentError;
use crate::providers::config::resolve_kind;
use crate::providers::{IssueProvider, ProviderKind, RedmineMetadataProvider};

/// Redmine or local project version discovery. Every role may read
/// versions (planning is read-mostly). Local returns the empty catalogue
/// without project discovery.
#[allow(dead_code)]
pub(crate) fn execute_version(
    role_value: Option<Role>,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    repository: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: VersionCommand,
) -> i32 {
    let caller = CallerContext::from_role(role_value);
    execute_version_with_caller(
        caller,
        provider_kind,
        api_base,
        repository,
        project_id,
        close_status_id,
        command,
    )
}

pub(crate) fn execute_version_with_caller(
    caller: CallerContext,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    repository: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: VersionCommand,
) -> i32 {
    if caller.is_managed_without_role() {
        return super::managed_denial(Capability::VersionRead.operation());
    }
    let capability = Capability::VersionRead;
    if !caller.allows(capability) {
        let role = caller.credential_role().expect("agent has a role");
        return super::permission_error(role, capability);
    }
    let role = caller
        .credential_role()
        .expect("authorized caller has a credential");
    match resolve_kind(role, provider_kind) {
        Ok(
            ProviderKind::Redmine
            | ProviderKind::Local
            | ProviderKind::Forgejo
            | ProviderKind::Gitlab,
        ) => {}
        Ok(ProviderKind::Gitea) => {
            return super::provider_error(PhasegentError::not_supported("gitea", "version"));
        }
        Ok(ProviderKind::Jira) => {
            return super::provider_error(PhasegentError::not_supported("jira", "version"));
        }
        Ok(ProviderKind::Linear) => {
            return super::provider_error(PhasegentError::not_supported("linear", "version"));
        }
        Ok(ProviderKind::Github) => {
            return super::provider_error(PhasegentError::not_supported("github", "version"));
        }
        Err(error) => return super::provider_error(error),
    }
    // Repository-aware resolution for project-scoped reads.
    // Explicit --project-id wins; otherwise discover the project that
    // owns the current Git origin's mirror. Local skips discovery
    // entirely (no project id, no network) and lists the empty catalogue.
    let resolved_kind = match resolve_kind(role, provider_kind) {
        Ok(kind) => kind,
        Err(error) => return super::provider_error(error),
    };
    let resolved_project_id: Option<String> = if !crate::cli::provider_context::capabilities_for(
        resolved_kind,
    )
    .project_discovery
        || project_id
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
    {
        // No discovery capability (Local, Forgejo) or an explicit value:
        // the attested scope is used as-is, with no origin heuristic.
        project_id.map(str::to_owned)
    } else {
        match super::project_resolution::resolve_redmine_project(
            role,
            api_base,
            repository,
            project_id,
            close_status_id,
        ) {
            Ok(Some(id)) => Some(id),
            Ok(None) => {
                let origin = crate::remote::resolve_origin()
                    .map(|remote| remote.repository)
                    .unwrap_or_else(|_| "current Git origin".to_owned());
                return super::provider_error(PhasegentError::config(format!(
                    "no Redmine project matches the current Git origin '{}'; pass --project-id or run 'PHASEGENT_ROLE=admin phasegent --provider redmine admin workflow bootstrap'",
                    origin
                )));
            }
            Err(error) => return super::provider_error(error),
        }
    };
    let provider = match super::provider_for(
        role,
        provider_kind,
        api_base,
        repository,
        resolved_project_id.as_deref(),
        close_status_id,
    ) {
        Ok(provider) => provider,
        Err(error) => return super::provider_error(error),
    };
    if !provider.supports(capability) {
        return super::provider_error(PhasegentError::not_supported(
            provider.kind().as_str(),
            capability.operation(),
        ));
    }
    match command {
        VersionCommand::List { page } => match page {
            Some(page) => super::print_result(provider.list_versions_page(page)),
            None => super::print_result(provider.list_project_versions()),
        },
    }
}
