//! The complete typed provider invocation context (issue 1201 P3).
//!
//! Every provider-dependent production route carries the raw optional
//! `--provider` plus the endpoint/repository/project/close-status overrides as
//! one value. Resolution always keeps the raw optional provider so an omitted
//! selection can never be promoted to an explicit one, and every provider
//! (including a configured Forgejo default) resolves through the same
//! selection chain.

use std::path::Path;

use crate::command::Invocation;
use crate::policy::Role;
use crate::providers::api::PhasegentError;
use crate::providers::{ProviderCapabilities, ProviderDispatcher, ProviderKind};

#[derive(Clone, Debug, Default)]
pub(crate) struct ProviderContext {
    /// The raw `--provider` flag; `None` means the invocation did not select
    /// one and must stay default-resolved.
    pub provider: Option<ProviderKind>,
    pub api_base: Option<String>,
    pub repository: Option<String>,
    pub project_id: Option<String>,
    pub close_status_id: Option<String>,
    pub(crate) invocation_role: Option<Role>,
}

impl ProviderContext {
    pub(crate) fn from_invocation(invocation: &Invocation) -> Self {
        Self {
            invocation_role: invocation.caller.credential_role(),
            provider: invocation.provider,
            api_base: invocation.api_base.clone(),
            repository: invocation.repository.clone(),
            project_id: invocation.project_id.clone(),
            close_status_id: invocation.close_status_id.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        provider: Option<ProviderKind>,
        api_base: Option<&str>,
        repository: Option<&str>,
        project_id: Option<&str>,
        close_status_id: Option<&str>,
    ) -> Self {
        Self {
            provider,
            api_base: api_base.map(str::to_owned),
            repository: repository.map(str::to_owned),
            project_id: project_id.map(str::to_owned),
            close_status_id: close_status_id.map(str::to_owned),
            invocation_role: None,
        }
    }

    pub(crate) fn validate_jira(&self) -> Result<(), PhasegentError> {
        crate::providers::jira::validate_options(
            self.api_base.as_deref(),
            self.repository.as_deref(),
            self.project_id.as_deref(),
            self.close_status_id.as_deref(),
        )
    }
    pub(crate) fn validate_linear(&self) -> Result<(), PhasegentError> {
        crate::providers::linear::validate_options(
            self.api_base.as_deref(),
            self.repository.as_deref(),
            self.project_id.as_deref(),
            self.close_status_id.as_deref(),
        )
    }

    /// Validate the raw selection without credentials or HTTP: an explicit
    /// Forgejo rejects project/close-status overrides. Every provider resolves
    /// through the common selection chain, so a configured default is admitted
    /// exactly like an explicit flag.
    pub(crate) fn validate(&self, role: Role) -> Result<(), PhasegentError> {
        let kind = crate::providers::config::resolve_kind(role, self.provider)?;
        if kind == ProviderKind::Jira {
            self.validate_jira()?;
            crate::providers::jira::JiraConfig::resolve(role)?;
        }
        if kind == ProviderKind::Linear {
            self.validate_linear()?;
            crate::providers::linear::LinearConfig::resolve(role)?;
        }
        if kind == ProviderKind::Forgejo
            && (self.project_id.is_some() || self.close_status_id.is_some())
        {
            return Err(PhasegentError::config(
                "Forgejo does not support --project-id or --close-status-id",
            ));
        }
        if kind == ProviderKind::Gitea
            && (self.project_id.is_some() || self.close_status_id.is_some())
        {
            return Err(PhasegentError::config(
                "Gitea does not support --project-id or --close-status-id",
            ));
        }
        if kind == ProviderKind::Github
            && (self.project_id.is_some() || self.close_status_id.is_some())
        {
            return Err(PhasegentError::config(
                "GitHub does not support --project-id or --close-status-id",
            ));
        }
        if kind == ProviderKind::Gitlab
            && (self.project_id.is_some() || self.close_status_id.is_some())
        {
            return Err(PhasegentError::config(
                "GitLab does not support --project-id or --close-status-id",
            ));
        }
        Ok(())
    }

    /// Resolve the dispatcher with the raw selection intact through the common
    /// selection chain. Incompatible Forgejo flags fail here, before any HTTP
    /// or mutation.
    pub(crate) fn resolve(&self, role: Role) -> Result<ProviderDispatcher, PhasegentError> {
        crate::cli::provider_for(
            role,
            self.provider,
            self.api_base.as_deref(),
            self.repository.as_deref(),
            self.project_id.as_deref(),
            self.close_status_id.as_deref(),
        )
    }

    /// The provider scope the raw selection resolves to, without building a
    /// credentialed provider and without any HTTP. `None` means the selection
    /// carries no provable scope, so callers keep normal default routing.
    pub(crate) fn resolved_scope(
        &self,
        role: Role,
    ) -> Result<Option<ResolvedScope>, PhasegentError> {
        self.validate(role)?;
        let kind = crate::providers::config::resolve_kind(role, self.provider)?;
        match kind {
            ProviderKind::Forgejo => {
                let config = crate::providers::forgejo::ForgejoConfig::resolve(
                    role,
                    self.api_base.as_deref(),
                    self.repository.as_deref(),
                )?;
                Ok(Some(ResolvedScope {
                    provider: kind,
                    project: config.repository().to_owned(),
                }))
            }
            ProviderKind::Gitea => {
                let config = crate::providers::gitea::GiteaConfig::resolve(
                    role,
                    self.api_base.as_deref(),
                    self.repository.as_deref(),
                )?;
                Ok(Some(ResolvedScope {
                    provider: kind,
                    project: config.repository().to_owned(),
                }))
            }
            ProviderKind::Jira => Ok(Some(ResolvedScope {
                provider: kind,
                project: crate::providers::jira::JiraConfig::resolve(role)?
                    .project_scope()
                    .to_owned(),
            })),
            ProviderKind::Linear => Ok(Some(ResolvedScope {
                provider: kind,
                project: crate::providers::linear::LinearConfig::resolve(role)?
                    .team_id()
                    .to_owned(),
            })),
            ProviderKind::Github => {
                let config = crate::providers::github::GithubConfig::resolve(
                    role,
                    self.api_base.as_deref(),
                    self.repository.as_deref(),
                )?;
                Ok(Some(ResolvedScope {
                    provider: kind,
                    project: config.repository().to_owned(),
                }))
            }
            ProviderKind::Gitlab => {
                let config = crate::providers::gitlab::GitlabConfig::resolve(
                    role,
                    self.api_base.as_deref(),
                    self.repository.as_deref(),
                )?;
                Ok(Some(ResolvedScope {
                    provider: kind,
                    project: config.repository().to_owned(),
                }))
            }
            ProviderKind::Redmine => Ok(crate::providers::RedmineConfig::resolve(
                role,
                self.api_base.as_deref(),
                self.project_id.as_deref(),
                self.close_status_id.as_deref(),
            )
            .ok()
            .and_then(|config| config.project_id)
            .map(|project| ResolvedScope {
                provider: kind,
                project,
            })),
            ProviderKind::Local => Ok(Some(ResolvedScope {
                provider: kind,
                project: "default".to_owned(),
            })),
        }
    }

    /// The fixed capability facts of the resolved provider, available without
    /// credentials or HTTP so lifecycle decisions stay local.
    pub(crate) fn capabilities(&self, role: Role) -> Result<ProviderCapabilities, PhasegentError> {
        let kind = crate::providers::config::resolve_kind(role, self.provider)?;
        Ok(capabilities_for(kind))
    }

    pub(crate) fn resolve_for_checkout(
        &self,
        role: Role,
        repo_path: &Path,
    ) -> Result<(ResolvedScope, ProviderDispatcher), PhasegentError> {
        self.validate(role)?;
        let kind = crate::providers::config::resolve_kind(role, self.provider)?;
        let project = match kind {
            ProviderKind::Forgejo => self.forgejo_checkout_project(role, repo_path)?,
            ProviderKind::Gitea => self.gitea_checkout_project(role, repo_path)?,
            ProviderKind::Github => self.github_checkout_project(repo_path)?,
            ProviderKind::Gitlab => self.gitlab_checkout_project(role, repo_path)?,
            ProviderKind::Redmine
            | ProviderKind::Jira
            | ProviderKind::Linear
            | ProviderKind::Local => match self.resolved_scope(role)? {
                Some(scope) => scope.project,
                None => {
                    return Err(PhasegentError::config(format!(
                        "could not resolve a {} project scope for the repository checkout at {}",
                        kind.as_str(),
                        repo_path.display()
                    )));
                }
            },
        };
        let scope = ResolvedScope {
            provider: kind,
            project: project.clone(),
        };
        let mut context = self.clone();
        context.provider = Some(kind);
        match kind {
            ProviderKind::Redmine => {
                context.repository = None;
                context.project_id = Some(project);
            }
            ProviderKind::Forgejo
            | ProviderKind::Gitea
            | ProviderKind::Github
            | ProviderKind::Gitlab => {
                context.repository = Some(project);
                context.project_id = None;
                context.close_status_id = None;
            }
            ProviderKind::Jira | ProviderKind::Linear | ProviderKind::Local => {
                context.repository = None;
                context.project_id = None;
                context.close_status_id = None;
            }
        }
        Ok((scope, context.resolve(role)?))
    }

    fn forgejo_checkout_project(
        &self,
        role: Role,
        repo_path: &Path,
    ) -> Result<String, PhasegentError> {
        let stored = crate::infra::config_file::runtime::load_forgejo_config(role)
            .map_err(PhasegentError::config)?
            .ok_or_else(|| {
                PhasegentError::config(
                    "Forgejo role configuration is not present; an operator must store the \
                     trusted instance and credential with `phasegent admin auth setup \
                     --provider forgejo --target-role <ROLE>` for the intended agent role",
                )
            })?;
        if let Some(explicit) = self.api_base.as_deref() {
            let selected = crate::providers::forgejo::ForgejoConfig::new(explicit, "owner/repo")?;
            let trusted =
                crate::providers::forgejo::ForgejoConfig::new(&stored.api_base, "owner/repo")?;
            if selected.api_base() != trusted.api_base() {
                return Err(PhasegentError::config(
                    "selected Forgejo endpoint does not match the role's trusted instance",
                ));
            }
        }
        let origin =
            crate::remote::forgejo_origin_evidence_at(repo_path).map_err(PhasegentError::config)?;
        let project = crate::providers::forgejo::ForgejoConfig::attest_origin_repository(
            &stored.api_base,
            &origin,
        )?;
        if let Some(repository) = self.repository.as_deref()
            && repository != project
        {
            return Err(PhasegentError::config(format!(
                "explicit repository '{repository}' does not attest the checkout repository '{project}'"
            )));
        }
        Ok(project)
    }

    fn gitea_checkout_project(
        &self,
        role: Role,
        repo_path: &Path,
    ) -> Result<String, PhasegentError> {
        let stored = crate::infra::config_file::runtime::load_gitea_config(role)
            .map_err(PhasegentError::config)?
            .ok_or_else(|| {
                PhasegentError::config("Gitea role instance is not configured for this role")
            })?;
        if let Some(explicit) = self.api_base.as_deref() {
            let selected = crate::providers::gitea::GiteaConfig::new(explicit, "owner/repo")?;
            let trusted =
                crate::providers::gitea::GiteaConfig::new(&stored.api_base, "owner/repo")?;
            if selected.api_base() != trusted.api_base() {
                return Err(PhasegentError::config(
                    "selected Gitea endpoint does not match the role's trusted instance",
                ));
            }
        }
        let origin =
            crate::remote::forgejo_origin_evidence_at(repo_path).map_err(PhasegentError::config)?;
        let project = crate::providers::gitea::GiteaConfig::new(&stored.api_base, "owner/repo")?
            .attest(&origin)?;
        if let Some(repository) = self.repository.as_deref()
            && repository != project
        {
            return Err(PhasegentError::config(format!(
                "explicit repository '{repository}' does not attest the checkout repository '{project}'"
            )));
        }
        Ok(project)
    }

    fn github_checkout_project(&self, repo_path: &Path) -> Result<String, PhasegentError> {
        let project = crate::remote::github_origin_at(repo_path).map_err(PhasegentError::config)?;
        crate::providers::github::GithubConfig::new(
            self.api_base
                .as_deref()
                .unwrap_or(crate::providers::github::API),
            &project,
        )?;
        if let Some(repository) = self.repository.as_deref()
            && !repository.eq_ignore_ascii_case(&project)
        {
            return Err(PhasegentError::config(format!(
                "explicit repository '{repository}' does not attest the checkout repository '{project}'"
            )));
        }
        Ok(project)
    }

    fn gitlab_checkout_project(
        &self,
        role: Role,
        repo_path: &Path,
    ) -> Result<String, PhasegentError> {
        let stored = crate::infra::config_file::runtime::load_gitlab_config(role)
            .map_err(PhasegentError::config)?
            .ok_or_else(|| {
                PhasegentError::config("GitLab role instance is not configured for this role")
            })?;
        let origin =
            crate::remote::gitlab_origin_evidence_at(repo_path).map_err(PhasegentError::config)?;
        let project = crate::providers::gitlab::GitlabConfig::attest_origin_repository(
            &stored.api_base,
            &origin,
        )?;
        if let Some(explicit) = self.api_base.as_deref() {
            let selected = crate::providers::gitlab::GitlabConfig::new(explicit, &project)?;
            let trusted = crate::providers::gitlab::GitlabConfig::new(&stored.api_base, &project)?;
            if selected.api_base() != trusted.api_base() {
                return Err(PhasegentError::config(
                    "selected GitLab endpoint does not match the role's trusted instance",
                ));
            }
        }
        if let Some(repository) = self.repository.as_deref()
            && repository != project
        {
            return Err(PhasegentError::config(format!(
                "explicit repository '{repository}' does not attest the checkout repository '{project}'"
            )));
        }
        Ok(project)
    }
}

/// The fixed capability facts of one provider kind, available without
/// credentials or HTTP.
pub(crate) fn capabilities_for(kind: ProviderKind) -> ProviderCapabilities {
    match kind {
        ProviderKind::Redmine => crate::providers::RedmineProvider::CAPABILITIES,
        ProviderKind::Local => crate::providers::local::LocalProvider::CAPABILITIES,
        ProviderKind::Forgejo => crate::providers::forgejo::ForgejoProvider::CAPABILITIES,
        ProviderKind::Gitea => crate::providers::gitea::GiteaProvider::CAPABILITIES,
        ProviderKind::Jira => crate::providers::jira::JiraProvider::CAPABILITIES,
        ProviderKind::Linear => crate::providers::linear::LinearProvider::CAPABILITIES,
        ProviderKind::Github => crate::providers::github::GithubProvider::CAPABILITIES,
        ProviderKind::Gitlab => crate::providers::gitlab::GitlabProvider::CAPABILITIES,
    }
}

/// The provider and project scope a raw selection resolves to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedScope {
    pub provider: ProviderKind,
    pub project: String,
}
