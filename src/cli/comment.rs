use crate::command::CommentCommand;
use crate::policy::{CallerContext, Capability, Role};
use crate::providers::api::PhasegentError;
use crate::providers::{IssueProvider, ProviderKind};

pub(super) fn check_native_id(
    role: Role,
    context: &super::provider_context::ProviderContext,
    issue: u64,
    id: crate::providers::api::CommentId,
    operation: &str,
) -> Result<(), i32> {
    if context.provider.is_some() || !id.is_uuid() {
        return Ok(());
    }
    let kind = match super::task_route::resolve_number_task(role, context, issue)
        .map_err(super::provider_error)?
    {
        Some(binding) => binding
            .key()
            .provider()
            .parse()
            .expect("validated task provider"),
        None => {
            crate::providers::config::resolve_kind(role, None).map_err(super::provider_error)?
        }
    };
    id.validate_for(kind, operation)
        .map_err(|message| super::usage_error(&message))
}

#[allow(dead_code)]
pub(crate) fn execute_comment(
    role_value: Option<Role>,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    repository: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: CommentCommand,
) -> i32 {
    let caller = CallerContext::from_role(role_value);
    execute_comment_with_caller(
        caller,
        provider_kind,
        api_base,
        repository,
        project_id,
        close_status_id,
        command,
    )
}

pub(crate) fn execute_comment_with_caller(
    caller: CallerContext,
    provider_kind: Option<ProviderKind>,
    api_base: Option<&str>,
    repository: Option<&str>,
    project_id: Option<&str>,
    close_status_id: Option<&str>,
    command: CommentCommand,
) -> i32 {
    let capability = match command {
        CommentCommand::Create { .. } => Capability::CommentCreate,
        CommentCommand::Get { .. } | CommentCommand::List { .. } => Capability::CommentRead,
        CommentCommand::FindMarker { .. } => Capability::CommentFindMarker,
    };
    if caller.is_managed_without_role() {
        return super::managed_denial(capability.operation());
    }
    if !caller.allows(capability) {
        let role = caller.credential_role().expect("agent has a role");
        return super::permission_error(role, capability);
    }
    let role = caller
        .credential_role()
        .expect("authorized caller has a credential");
    // Operator comments need no child `--authorized` flag; explicit
    // orchestrator agents keep the existing exemption while executor and
    // reviewer still require the flag. Managed sessions already failed
    // closed above.
    let is_operator = caller.is_operator();
    if let CommentCommand::Create { authorized, .. } = &command
        && !is_operator
        && role != Role::Orchestrator
        && !authorized
    {
        return super::structured_error(
            serde_json::json!({
                "kind":"authorization",
                "operation":"comment create",
                "message":"executor and reviewer comment creation requires --authorized"
            }),
            2,
        );
    }
    if matches!(&command, CommentCommand::Create { .. })
        && provider_kind != Some(ProviderKind::Local)
        && let Err(code) = super::prepare_config()
    {
        return code;
    }
    // One-shot `--body-file` input (issue 298): after the permission
    // and authorization gates, read and validate the local file before
    // any provider resolution or network access. A read/validation
    // failure exits with the file preserved.
    let body_input = match crate::body_file::resolve_for_comment(&command) {
        Some(Ok(resolved)) => resolved,
        Some(Err((operation, message))) => {
            return super::structured_error(
                serde_json::json!({"kind":"argument", "operation":operation, "message":message}),
                2,
            );
        }
        None => None,
    };
    let number = match &command {
        CommentCommand::Create { issue, .. }
        | CommentCommand::Get { issue, .. }
        | CommentCommand::List { issue, .. }
        | CommentCommand::FindMarker { issue, .. } => *issue,
    };
    let route_context = super::provider_context::ProviderContext::from_parts(
        provider_kind,
        api_base,
        repository,
        project_id,
        close_status_id,
    );
    if let CommentCommand::Get { comment, .. } = &command
        && let Err(code) = check_native_id(role, &route_context, number, *comment, "comment get")
    {
        return code;
    }
    let routed = match super::task_route::resolve_single_number(role, &route_context, number) {
        Ok(route) => route,
        Err(error) => return super::provider_error(error),
    };
    let is_routed = routed.is_some();
    // A durable task identity already pins the project, so the Redmine
    // scope guard compares against that project instead of re-discovering
    // one from the current checkout. Discovery would build a second
    // provider from the configured default endpoint, which is exactly the
    // endpoint a bound task must never reach.
    let routed_project = routed
        .as_ref()
        .map(|route| route.binding.key().project().to_owned());
    let expected_project = routed_project.as_deref().or(project_id);
    if !is_routed
        && let Err(error) = super::scope_guard::preflight_issue_scope(role, &route_context, number)
    {
        return super::provider_error(error);
    }
    let provider = match routed {
        Some(route) => route.provider,
        None => match super::provider_for(
            role,
            provider_kind,
            api_base,
            repository,
            project_id,
            close_status_id,
        ) {
            Ok(provider) => provider,
            Err(error) => return super::provider_error(error),
        },
    };
    if !provider.supports(capability) {
        return super::provider_error(PhasegentError::not_supported(
            provider.kind().as_str(),
            capability.operation(),
        ));
    }
    // Durable pre-HTTP scope guard (issue 1201 P3): a numbered Forgejo
    // binding is never addressed through an omitted or conflicting
    // provider. The read-only local check runs before any provider
    // request, and legacy non-repository checkouts are unaffected.
    if !is_routed && let Err(error) = super::scope_guard::verify_issue_scope(&provider, number) {
        return super::provider_error(error);
    }
    // Single-number scope guard (issue 394 P3 pre-write): comment outputs
    // carry no project ref, so every arm does a read-only GET-check via the
    // shared helper before any PUT/GET. Reuses the enforce path; no new
    // discovery chains.
    match command {
        CommentCommand::Create { issue, marker, .. } => {
            if marker.is_empty() {
                return super::structured_error(
                    serde_json::json!({
                        "kind":"argument",
                        "operation":"comment create",
                        "message":"--marker cannot be empty"
                    }),
                    2,
                );
            }
            let (body, body_file) = match body_input.as_ref() {
                Some((body, body_file)) => (body.as_str(), body_file.as_ref()),
                None => {
                    return super::structured_error(
                        serde_json::json!({
                            "kind":"argument",
                            "operation":"comment create",
                            "message":"--body or --body-file is required"
                        }),
                        2,
                    );
                }
            };
            if !body.contains(&marker) {
                return super::structured_error(
                    serde_json::json!({
                        "kind":"argument",
                        "operation":"comment create",
                        "message":"--body or --body-file content must contain --marker"
                    }),
                    2,
                );
            }
            if let Err(error) = super::project_resolution::verify_redmine_scope_before_write(
                role,
                api_base,
                repository,
                expected_project,
                close_status_id,
                provider.kind(),
                &provider,
                issue,
            ) {
                return super::provider_error(error);
            }
            let result = provider.create_comment(issue, body, &marker);
            if result.is_ok() {
                // Phase 2 tool-driven auto (issue 443): a successful
                // comment implies `In Review` via `auto_route_next`.
                // Best-effort timer only; failures stay on stderr so
                // the stdout comment JSON is byte-identical. Local
                // stays a silent `Skipped` inside the helper.
                if let Some(target) = crate::lifecycle_auto::auto_route_next(
                    issue,
                    crate::lifecycle_auto::ToolSignal::CommentCreated,
                ) {
                    super::report_local_warnings(
                        "comment create",
                        crate::lifecycle_auto::auto_transition_timer(
                            issue,
                            provider.kind(),
                            target,
                        )
                        .warning(),
                    );
                }
            }
            let exit = super::print_result(result);
            // Default cleanup runs only on success; any failure above
            // kept the file (the deletion helper is a no-op there).
            if exit == 0
                && let Some(body_file) = body_file
                && let Some(warning) = body_file.cleanup_after_success()
            {
                super::report_local_warnings("comment create", Some(warning));
            }
            exit
        }
        CommentCommand::Get { issue, comment } => {
            if let Err(error) = super::project_resolution::verify_redmine_scope_before_write(
                role,
                api_base,
                repository,
                expected_project,
                close_status_id,
                provider.kind(),
                &provider,
                issue,
            ) {
                return super::provider_error(error);
            }
            super::print_result(provider.get_comment(issue, comment))
        }
        CommentCommand::List { issue, page } => {
            if let Err(error) = super::project_resolution::verify_redmine_scope_before_write(
                role,
                api_base,
                repository,
                expected_project,
                close_status_id,
                provider.kind(),
                &provider,
                issue,
            ) {
                return super::provider_error(error);
            }
            if let Some(page) = page {
                return super::print_result(provider.list_comments_page(issue, page).and_then(
                    |page| {
                        page.with_context(serde_json::json!({"issue": issue}))
                            .map_err(crate::providers::api::PhasegentError::config)
                    },
                ));
            }
            match provider.list_comments(issue) {
                Ok(comments) => {
                    super::print_json(&serde_json::json!({"issue": issue, "comments": comments}))
                }
                Err(error) => super::provider_error(error),
            }
        }
        CommentCommand::FindMarker { issue, marker } => {
            if let Err(error) = super::project_resolution::verify_redmine_scope_before_write(
                role,
                api_base,
                repository,
                expected_project,
                close_status_id,
                provider.kind(),
                &provider,
                issue,
            ) {
                return super::provider_error(error);
            }
            super::print_result(provider.find_marker(issue, &marker))
        }
    }
}
