//! Local-only link scope resolution: provider literal plus project.
//!
//! No network and no default fallback: a scope that cannot be selected
//! explicitly or read from stored config is reported as unresolved so
//! callers fail closed with a structured BLOCKED-style error instead of
//! assigning issues to an unrelated provider/project. Role-less
//! invocations resolve stored config as the orchestrator for scope
//! purposes only; permission passthrough is unchanged and lives in the
//! CLI layer.

//! P3 integration API.
#![allow(dead_code)]

use crate::policy::Role;
use crate::providers::ProviderKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkScope {
    /// Provider literal for [`crate::branch_links::IssueKey`]
    /// (`redmine`/`local`).
    pub provider: String,
    /// Stable project identifier for that provider (Redmine project id
    /// or `default`).
    pub project: String,
}

/// Resolve the link scope from explicit CLI overrides plus stored config,
/// without any network access. Returns `Ok(None)` when no provider can be
/// selected without guessing; returns `Err` when a selected provider
/// lacks its required project (BLOCKED-style: the caller must not assign
/// the issue elsewhere).
pub fn resolve_link_scope(
    role: Option<Role>,
    explicit_provider: Option<ProviderKind>,
    repository: Option<&str>,
    project_id: Option<&str>,
) -> Result<Option<LinkScope>, String> {
    resolve_link_scope_with_options(role, explicit_provider, repository, project_id, None, None)
}

pub(crate) fn resolve_link_scope_with_options(
    role: Option<Role>,
    explicit_provider: Option<ProviderKind>,
    repository: Option<&str>,
    project_id: Option<&str>,
    api_base: Option<&str>,
    close_status_id: Option<&str>,
) -> Result<Option<LinkScope>, String> {
    let effective = role.unwrap_or(Role::Orchestrator);
    let literal = match select_provider_literal(effective, explicit_provider)? {
        Some(literal) => literal,
        None => return Ok(None),
    };
    match literal.as_str() {
        "redmine" => match project_id.map(str::trim).filter(|v| !v.is_empty()) {
            Some(project) => Ok(Some(LinkScope {
                provider: "redmine".to_owned(),
                project: project.to_owned(),
            })),
            None => Err(
                "cannot scope branch link: redmine links need an explicit --project-id; \
                refusing to assign the issue without a project"
                    .to_owned(),
            ),
        },
        "local" => Ok(Some(LinkScope {
            provider: "local".to_owned(),
            project: "default".to_owned(),
        })),
        "forgejo" => {
            let config =
                crate::providers::forgejo::ForgejoConfig::resolve(effective, None, repository)
                    .map_err(|error| {
                        let body = error.json();
                        let detail = body
                            .get("message")
                            .and_then(|value| value.as_str())
                            .unwrap_or("Forgejo repository is unresolved");
                        format!("cannot scope branch link: {detail}")
                    })?;
            Ok(Some(LinkScope {
                provider: "forgejo".to_owned(),
                project: config.repository().to_owned(),
            }))
        }
        "gitea" => {
            if project_id.is_some() || close_status_id.is_some() {
                return Err("Gitea does not support --project-id or --close-status-id".to_owned());
            }
            let config =
                crate::providers::gitea::GiteaConfig::resolve(effective, api_base, repository)
                    .map_err(|error| {
                        let body = error.json();
                        let detail = body
                            .get("message")
                            .and_then(|value| value.as_str())
                            .unwrap_or("Gitea project path is unresolved");
                        format!("cannot scope branch link: {detail}")
                    })?;
            Ok(Some(LinkScope {
                provider: "gitea".to_owned(),
                project: config.repository().to_owned(),
            }))
        }
        "jira" => {
            let effective = role.ok_or("Jira scope requires a caller role")?;
            crate::providers::jira::validate_options(
                api_base,
                repository,
                project_id,
                close_status_id,
            )
            .map_err(|e| e.to_string())?;
            let config = crate::providers::jira::JiraConfig::resolve(effective)
                .map_err(|e| e.to_string())?;
            Ok(Some(LinkScope {
                provider: literal,
                project: config.project_scope().to_owned(),
            }))
        }
        "linear" => {
            crate::providers::linear::validate_options(
                api_base,
                repository,
                project_id,
                close_status_id,
            )
            .map_err(|e| e.to_string())?;
            let config = crate::providers::linear::LinearConfig::resolve(effective)
                .map_err(|e| e.to_string())?;
            Ok(Some(LinkScope {
                provider: literal,
                project: config.team_id().to_owned(),
            }))
        }
        "github" => {
            if project_id.is_some() || close_status_id.is_some() {
                return Err("GitHub does not support --project-id or --close-status-id".to_owned());
            }
            let config =
                crate::providers::github::GithubConfig::resolve(effective, api_base, repository)
                    .map_err(|error| {
                        let body = error.json();
                        let detail = body
                            .get("message")
                            .and_then(|value| value.as_str())
                            .unwrap_or("GitHub project path is unresolved");
                        format!("cannot scope branch link: {detail}")
                    })?;
            Ok(Some(LinkScope {
                provider: "github".to_owned(),
                project: config.repository().to_owned(),
            }))
        }
        "gitlab" => {
            let config =
                crate::providers::gitlab::GitlabConfig::resolve(effective, None, repository)
                    .map_err(|error| {
                        let body = error.json();
                        let detail = body
                            .get("message")
                            .and_then(|value| value.as_str())
                            .unwrap_or("GitLab project path is unresolved");
                        format!("cannot scope branch link: {detail}")
                    })?;
            Ok(Some(LinkScope {
                provider: "gitlab".to_owned(),
                project: config.repository().to_owned(),
            }))
        }
        other => Err(format!(
            "cannot scope branch link: unknown provider '{other}'"
        )),
    }
}

/// Select the provider literal without a default fallback: explicit flag,
/// then `PHASEGENT_PROVIDER` / `PHASEGENT_DEFAULT_PROVIDER` env, then
/// stored effective role config. `Ok(None)` means nothing selected the
/// provider, so the caller must not guess one.
fn select_provider_literal(
    role: Role,
    explicit: Option<ProviderKind>,
) -> Result<Option<String>, String> {
    if let Some(kind) = explicit {
        return Ok(Some(kind.as_str().to_owned()));
    }
    for name in ["PHASEGENT_PROVIDER", "PHASEGENT_DEFAULT_PROVIDER"] {
        if let Ok(raw) = std::env::var(name) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let kind: ProviderKind = trimmed
                .parse()
                .map_err(|error: String| format!("cannot scope branch link: {error}"))?;
            return Ok(Some(kind.as_str().to_owned()));
        }
    }
    stored_provider(role)
}

fn stored_provider(role: Role) -> Result<Option<String>, String> {
    let config = crate::auth::load_config(role).map_err(|error| {
        format!("cannot scope branch link: could not read stored config: {error}")
    })?;
    Ok(config
        .and_then(|config| config.provider)
        .map(|provider| provider.trim().to_owned())
        .filter(|provider| !provider.is_empty()))
}
