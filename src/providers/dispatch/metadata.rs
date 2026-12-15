#[allow(unused_imports)]
use crate::policy::Capability;
#[allow(unused_imports)]
use crate::providers::ProviderDispatcher;
#[allow(unused_imports)]
use crate::providers::api::{CommentOutput, IssueSummary, PhasegentError};
use crate::providers::local::LocalProvider;
#[allow(unused_imports)]
use crate::providers::{
    IssueProvider, ProviderCapabilities, ProviderKind, RedmineIssueStatus, RedmineMetadataProvider,
    RedmineProject, RedmineProvider, RedmineVersion,
};

impl RedmineMetadataProvider for RedmineProvider {
    type Error = PhasegentError;
    fn list_projects_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineProject>, Self::Error> {
        RedmineProvider::list_projects_page(self, page)
    }
    fn list_versions_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineVersion>, Self::Error> {
        RedmineProvider::list_versions_page(self, page)
    }

    fn list_projects(&self) -> Result<Vec<RedmineProject>, Self::Error> {
        RedmineProvider::list_projects(self)
    }

    fn create_project(
        &self,
        name: &str,
        identifier: &str,
        description: Option<&str>,
    ) -> Result<RedmineProject, Self::Error> {
        RedmineProvider::create_project(self, name, identifier, description)
    }

    fn list_issue_statuses(&self) -> Result<Vec<RedmineIssueStatus>, Self::Error> {
        RedmineProvider::list_issue_statuses(self)
    }

    fn list_project_versions(&self) -> Result<Vec<RedmineVersion>, Self::Error> {
        RedmineProvider::list_versions(self)
    }
}

impl RedmineMetadataProvider for ProviderDispatcher {
    type Error = PhasegentError;
    fn list_projects_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineProject>, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.list_projects_page(page),
            Self::Local(provider) => provider.list_projects_page(page),
            Self::Forgejo(provider) => provider.list_projects_page(page),
            Self::Gitea(_) => Err(PhasegentError::not_supported("gitea", "list_projects_page")),
            Self::Jira(_) => Err(PhasegentError::not_supported("jira", "list_projects_page")),
            Self::Linear(_) => Err(PhasegentError::not_supported(
                "linear",
                "list_projects_page",
            )),
            Self::Github(_) => Err(PhasegentError::not_supported(
                "github",
                "list_projects_page",
            )),
            Self::Gitlab(provider) => provider.list_projects_page(page),
        }
    }
    fn list_versions_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineVersion>, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.list_versions_page(page),
            Self::Local(provider) => provider.list_versions_page(page),
            Self::Forgejo(provider) => provider.list_versions_page(page),
            Self::Gitea(_) => Err(PhasegentError::not_supported("gitea", "list_versions_page")),
            Self::Jira(_) => Err(PhasegentError::not_supported("jira", "list_versions_page")),
            Self::Linear(_) => Err(PhasegentError::not_supported(
                "linear",
                "list_versions_page",
            )),
            Self::Github(_) => Err(PhasegentError::not_supported(
                "github",
                "list_versions_page",
            )),
            Self::Gitlab(provider) => provider.list_versions_page(page),
        }
    }

    fn list_projects(&self) -> Result<Vec<RedmineProject>, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.list_projects(),
            Self::Local(provider) => provider.list_projects(),
            Self::Forgejo(provider) => provider.list_projects(),
            Self::Gitea(_) => Err(PhasegentError::not_supported("gitea", "list_projects")),
            Self::Jira(_) => Err(PhasegentError::not_supported("jira", "list_projects")),
            Self::Linear(_) => Err(PhasegentError::not_supported("linear", "list_projects")),
            Self::Github(_) => Err(PhasegentError::not_supported("github", "list_projects")),
            Self::Gitlab(provider) => provider.list_projects(),
        }
    }

    fn create_project(
        &self,
        name: &str,
        identifier: &str,
        description: Option<&str>,
    ) -> Result<RedmineProject, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.create_project(name, identifier, description),
            Self::Local(provider) => provider.create_project(name, identifier, description),
            Self::Forgejo(provider) => provider.create_project(name, identifier, description),
            Self::Gitea(_) => Err(PhasegentError::not_supported("gitea", "create_project")),
            Self::Jira(_) => Err(PhasegentError::not_supported("jira", "create_project")),
            Self::Linear(_) => Err(PhasegentError::not_supported("linear", "create_project")),
            Self::Github(_) => Err(PhasegentError::not_supported("github", "create_project")),
            Self::Gitlab(provider) => provider.create_project(name, identifier, description),
        }
    }

    fn list_issue_statuses(&self) -> Result<Vec<RedmineIssueStatus>, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.list_issue_statuses(),
            Self::Local(provider) => provider.list_issue_statuses(),
            Self::Forgejo(provider) => provider.list_issue_statuses(),
            Self::Gitea(_) => Err(PhasegentError::not_supported(
                "gitea",
                "list_issue_statuses",
            )),
            Self::Jira(_) => Err(PhasegentError::not_supported("jira", "list_issue_statuses")),
            Self::Linear(_) => Err(PhasegentError::not_supported(
                "linear",
                "list_issue_statuses",
            )),
            Self::Github(_) => Err(PhasegentError::not_supported(
                "github",
                "list_issue_statuses",
            )),
            Self::Gitlab(provider) => provider.list_issue_statuses(),
        }
    }

    fn list_project_versions(&self) -> Result<Vec<RedmineVersion>, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.list_project_versions(),
            Self::Local(provider) => provider.list_project_versions(),
            Self::Forgejo(provider) => provider.list_project_versions(),
            Self::Gitea(_) => Err(PhasegentError::not_supported(
                "gitea",
                "list_project_versions",
            )),
            Self::Jira(_) => Err(PhasegentError::not_supported(
                "jira",
                "list_project_versions",
            )),
            Self::Linear(_) => Err(PhasegentError::not_supported(
                "linear",
                "list_project_versions",
            )),
            Self::Github(_) => Err(PhasegentError::not_supported(
                "github",
                "list_project_versions",
            )),
            Self::Gitlab(provider) => provider.list_project_versions(),
        }
    }
}

impl RedmineMetadataProvider for LocalProvider {
    type Error = PhasegentError;
    fn list_projects_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineProject>, Self::Error> {
        LocalProvider::list_projects_page(self, page)
    }
    fn list_versions_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineVersion>, Self::Error> {
        LocalProvider::list_versions_page(self, page)
    }

    fn list_projects(&self) -> Result<Vec<RedmineProject>, Self::Error> {
        LocalProvider::list_projects(self)
    }

    fn create_project(
        &self,
        name: &str,
        identifier: &str,
        description: Option<&str>,
    ) -> Result<RedmineProject, Self::Error> {
        LocalProvider::create_project(self, name, identifier, description)
    }

    fn list_issue_statuses(&self) -> Result<Vec<RedmineIssueStatus>, Self::Error> {
        LocalProvider::list_issue_statuses(self)
    }

    fn list_project_versions(&self) -> Result<Vec<RedmineVersion>, Self::Error> {
        LocalProvider::list_versions(self)
    }
}
