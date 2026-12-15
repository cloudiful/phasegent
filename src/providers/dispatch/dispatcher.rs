#[allow(unused_imports)]
use crate::policy::Capability;
#[allow(unused_imports)]
use crate::providers::api::{CommentOutput, IssueSummary, PhasegentError};
use crate::providers::local::LocalProvider;
#[allow(unused_imports)]
use crate::providers::{
    IssueProvider, ProviderCapabilities, ProviderKind, RedmineIssueStatus, RedmineMetadataProvider,
    RedmineProject, RedmineProvider, RedmineVersion,
};

/// The resolved tracking provider for one invocation. Only the two
/// supported providers exist; a retired name never reaches this type
/// because [`crate::providers::config::resolve_kind`] rejects it first.
pub enum ProviderDispatcher {
    Redmine(RedmineProvider),
    /// Local backend (SQLite-first, PG reserved).
    Local(LocalProvider),
    Forgejo(crate::providers::forgejo::ForgejoProvider),
    Gitea(crate::providers::gitea::GiteaProvider),
    Jira(crate::providers::jira::JiraProvider),
    Linear(crate::providers::linear::LinearProvider),
    Github(crate::providers::github::GithubProvider),
    Gitlab(crate::providers::gitlab::GitlabProvider),
}

impl ProviderDispatcher {
    pub fn redmine(
        role: crate::policy::Role,
        config: crate::providers::config::RedmineConfig,
    ) -> Result<Self, PhasegentError> {
        Ok(Self::Redmine(RedmineProvider::for_role(role, config)?))
    }

    pub fn forgejo(
        role: crate::policy::Role,
        config: crate::providers::forgejo::ForgejoConfig,
    ) -> Result<Self, PhasegentError> {
        Ok(Self::Forgejo(
            crate::providers::forgejo::ForgejoProvider::for_role(config, role)?,
        ))
    }

    pub fn gitea(
        role: crate::policy::Role,
        config: crate::providers::gitea::GiteaConfig,
    ) -> Result<Self, PhasegentError> {
        Ok(Self::Gitea(
            crate::providers::gitea::GiteaProvider::for_role(config, role)?,
        ))
    }
    pub fn jira(
        role: crate::policy::Role,
        config: crate::providers::jira::JiraConfig,
    ) -> Result<Self, PhasegentError> {
        Ok(Self::Jira(crate::providers::jira::JiraProvider::for_role(
            config, role,
        )?))
    }
    pub fn linear(
        role: crate::policy::Role,
        config: crate::providers::linear::LinearConfig,
    ) -> Result<Self, PhasegentError> {
        Ok(Self::Linear(
            crate::providers::linear::LinearProvider::for_role(config, role)?,
        ))
    }
    pub fn github(
        role: crate::policy::Role,
        config: crate::providers::github::GithubConfig,
    ) -> Result<Self, PhasegentError> {
        Ok(Self::Github(
            crate::providers::github::GithubProvider::for_role(config, role)?,
        ))
    }
    pub fn gitlab(
        role: crate::policy::Role,
        config: crate::providers::gitlab::GitlabConfig,
    ) -> Result<Self, PhasegentError> {
        Ok(Self::Gitlab(
            crate::providers::gitlab::GitlabProvider::for_role(config, role)?,
        ))
    }

    /// Local backend. SQLite opens synchronously with no credentials;
    /// the PostgreSQL variant stays reserved in `PgLocalProvider`.
    pub fn local(provider: LocalProvider) -> Self {
        Self::Local(provider)
    }

    pub const fn kind(&self) -> ProviderKind {
        match self {
            Self::Redmine(_) => ProviderKind::Redmine,
            Self::Local(_) => ProviderKind::Local,
            Self::Forgejo(_) => ProviderKind::Forgejo,
            Self::Gitea(_) => ProviderKind::Gitea,
            Self::Jira(_) => ProviderKind::Jira,
            Self::Linear(_) => ProviderKind::Linear,
            Self::Github(_) => ProviderKind::Github,
            Self::Gitlab(_) => ProviderKind::Gitlab,
        }
    }
}
