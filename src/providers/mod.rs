pub mod api;
pub mod config;
pub mod dispatch;
pub mod forgejo;
pub mod gitea;
pub mod github;
pub mod gitlab;
pub mod index;
pub mod index_store;
pub mod jira;
pub mod linear;
pub mod local;
pub mod redmine;
pub(crate) mod scope;

use crate::policy::Capability;

pub use api::{CommentOutput, IssueSearchOptions, IssueSearchResult, IssueSummary};
pub use config::{ProviderKind, RedmineConfig, RedmineProvider};
pub use dispatch::ProviderDispatcher;
pub use redmine::model::{RedmineIssueStatus, RedmineProject, RedmineVersion};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(dead_code)]
pub struct ProviderCapabilities {
    pub issue_lifecycle: bool,
    pub comments: bool,
    /// The provider discovers a project from the repository origin (Redmine).
    /// Providers without it use their attested scope only.
    pub project_discovery: bool,
    /// The provider keeps unscoped numeric lease compatibility for history
    /// that carries no durable task or scope evidence (Redmine and Local).
    pub legacy_numeric_leases: bool,
}

#[allow(dead_code)]
pub trait IssueProvider {
    type Error;

    fn capabilities(&self) -> ProviderCapabilities;
    fn supports(&self, capability: Capability) -> bool;
    fn get_issue(&self, number: u64) -> Result<IssueSummary, Self::Error>;
    fn search_issues(&self, options: &IssueSearchOptions)
    -> Result<IssueSearchResult, Self::Error>;
    fn search_issue_page(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<crate::providers::api::IssueSummaryPage, Self::Error>;
    fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, Self::Error>;
    fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, Self::Error>;
    fn close_issue(&self, number: u64) -> Result<IssueSummary, Self::Error>;
    fn create_comment(
        &self,
        issue: u64,
        body: &str,
        marker: &str,
    ) -> Result<CommentOutput, Self::Error>;
    fn get_comment(
        &self,
        issue: u64,
        comment: crate::providers::api::CommentId,
    ) -> Result<CommentOutput, Self::Error>;
    fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, Self::Error>;
    /// Full bodies of every comment/note on the issue, in provider
    /// order. Backs `comment list`: one approved read path so agents
    /// never need raw `?include=journals` calls for bulk reads.
    fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, Self::Error>;
    fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<CommentOutput>, Self::Error>;
}

pub trait RedmineMetadataProvider {
    type Error;

    fn list_projects(&self) -> Result<Vec<RedmineProject>, Self::Error>;
    fn list_projects_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineProject>, Self::Error>;
    fn list_versions_page(
        &self,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<RedmineVersion>, Self::Error>;
    fn create_project(
        &self,
        name: &str,
        identifier: &str,
        description: Option<&str>,
    ) -> Result<RedmineProject, Self::Error>;
    fn list_issue_statuses(&self) -> Result<Vec<RedmineIssueStatus>, Self::Error>;
    fn list_project_versions(&self) -> Result<Vec<RedmineVersion>, Self::Error>;
}
