#[allow(unused_imports)]
use crate::policy::Capability;
#[allow(unused_imports)]
use crate::providers::ProviderDispatcher;
#[allow(unused_imports)]
use crate::providers::api::{
    CommentId, CommentOutput, IssueSearchOptions, IssueSearchResult, IssueSummary, PhasegentError,
};
use crate::providers::local::LocalProvider;
#[allow(unused_imports)]
use crate::providers::{IssueProvider, ProviderCapabilities, ProviderKind, RedmineProvider};

impl IssueProvider for RedmineProvider {
    type Error = PhasegentError;

    fn capabilities(&self) -> ProviderCapabilities {
        RedmineProvider::capabilities(self)
    }

    fn supports(&self, capability: Capability) -> bool {
        RedmineProvider::supports(self, capability)
    }

    fn get_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        RedmineProvider::get_issue(self, number)
    }

    fn search_issues(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSearchResult, Self::Error> {
        RedmineProvider::search_issues(self, options)
    }

    fn search_issue_page(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<crate::providers::api::IssueSummaryPage, Self::Error> {
        RedmineProvider::search_issue_page(self, options)
    }

    fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, Self::Error> {
        RedmineProvider::create_issue(self, title, body)
    }

    fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, Self::Error> {
        RedmineProvider::update_body(self, number, body)
    }

    fn close_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        RedmineProvider::close_issue(self, number)
    }

    fn create_comment(
        &self,
        issue: u64,
        body: &str,
        marker: &str,
    ) -> Result<CommentOutput, Self::Error> {
        RedmineProvider::create_comment(self, issue, body, marker)
    }

    fn get_comment(&self, issue: u64, comment: CommentId) -> Result<CommentOutput, Self::Error> {
        RedmineProvider::get_comment(self, issue, comment.numeric()?)
    }

    fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, Self::Error> {
        RedmineProvider::find_marker(self, issue, marker)
    }

    fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, Self::Error> {
        RedmineProvider::list_comments(self, issue)
    }
    fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<CommentOutput>, Self::Error> {
        RedmineProvider::list_comments_page(self, issue, page)
    }
}

impl IssueProvider for ProviderDispatcher {
    type Error = PhasegentError;

    fn capabilities(&self) -> ProviderCapabilities {
        match self {
            Self::Redmine(provider) => provider.capabilities(),
            Self::Local(provider) => provider.capabilities(),
            Self::Gitea(provider) => provider.capabilities(),
            Self::Forgejo(provider) => provider.capabilities(),
            Self::Jira(_) => crate::providers::jira::JiraProvider::CAPABILITIES,
            Self::Linear(provider) => provider.capabilities(),
            Self::Github(provider) => provider.capabilities(),
            Self::Gitlab(provider) => provider.capabilities(),
        }
    }

    fn supports(&self, capability: Capability) -> bool {
        match self {
            Self::Redmine(provider) => provider.supports(capability),
            Self::Local(provider) => provider.supports(capability),
            Self::Gitea(provider) => provider.supports(capability),
            Self::Forgejo(provider) => provider.supports(capability),
            Self::Jira(_) => matches!(
                capability,
                Capability::IssueRead
                    | Capability::IssueSearch
                    | Capability::IssueCreate
                    | Capability::IssueUpdateBody
                    | Capability::IssueClose
                    | Capability::CommentRead
                    | Capability::CommentCreate
                    | Capability::CommentFindMarker
            ),
            Self::Linear(provider) => provider.supports(capability),
            Self::Github(provider) => provider.supports(capability),
            Self::Gitlab(provider) => provider.supports(capability),
        }
    }

    fn get_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.get_issue(number),
            Self::Local(provider) => provider.get_issue(number),
            Self::Gitea(provider) => provider.get_issue(number),
            Self::Forgejo(provider) => provider.get_issue(number),
            Self::Jira(provider) => provider.get_issue(number),
            Self::Linear(provider) => provider.get_issue(number),
            Self::Github(provider) => provider.get_issue(number),
            Self::Gitlab(provider) => provider.get_issue(number),
        }
    }

    fn search_issues(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSearchResult, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.search_issues(options),
            Self::Local(provider) => provider.search_issues(options),
            Self::Gitea(provider) => provider.issues().search_issues(options),
            Self::Forgejo(provider) => provider.search_issues(options),
            Self::Jira(provider) => provider.search_issues(options),
            Self::Linear(provider) => provider.search_issues(options),
            Self::Github(provider) => provider.search_issues(options),
            Self::Gitlab(provider) => provider.search_issues(options),
        }
    }

    fn search_issue_page(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<crate::providers::api::IssueSummaryPage, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.search_issue_page(options),
            Self::Local(provider) => provider.search_issue_page(options),
            Self::Gitea(provider) => provider.issues().search_issue_page(options),
            Self::Forgejo(provider) => provider.search_issue_page(options),
            Self::Jira(provider) => provider.search_issue_page(options),
            Self::Linear(provider) => provider.search_issue_page(options),
            Self::Github(provider) => provider.search_issue_page(options),
            Self::Gitlab(provider) => provider.search_issue_page(options),
        }
    }

    fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.create_issue(title, body),
            Self::Local(provider) => provider.create_issue(title, body),
            Self::Gitea(provider) => provider.issues().create_issue(title, body),
            Self::Forgejo(provider) => provider.create_issue(title, body),
            Self::Jira(provider) => provider.create_issue(title, body),
            Self::Linear(provider) => provider.create_issue(title, body),
            Self::Github(provider) => provider.create_issue(title, body),
            Self::Gitlab(provider) => provider.create_issue(title, body),
        }
    }

    fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.update_body(number, body),
            Self::Local(provider) => provider.update_body(number, body),
            Self::Gitea(provider) => provider.issues().update_body(number, body),
            Self::Forgejo(provider) => provider.update_body(number, body),
            Self::Jira(provider) => provider.update_body(number, body),
            Self::Linear(provider) => provider.update_body(number, body),
            Self::Github(provider) => provider.update_body(number, body),
            Self::Gitlab(provider) => provider.update_body(number, body),
        }
    }

    fn close_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.close_issue(number),
            Self::Local(provider) => provider.close_issue(number),
            Self::Gitea(provider) => provider.issues().close_issue(number),
            Self::Forgejo(provider) => provider.close_issue(number),
            Self::Jira(provider) => provider.close_issue(number),
            Self::Linear(provider) => provider.close_issue(number),
            Self::Github(provider) => provider.close_issue(number),
            Self::Gitlab(provider) => provider.close_issue(number),
        }
    }

    fn create_comment(
        &self,
        issue: u64,
        body: &str,
        marker: &str,
    ) -> Result<CommentOutput, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.create_comment(issue, body, marker),
            Self::Local(provider) => provider.create_comment(issue, body, marker),
            Self::Gitea(provider) => provider.issues().create_comment(issue, body, marker),
            Self::Forgejo(provider) => provider.create_comment(issue, body, marker),
            Self::Jira(provider) => provider.create_comment(issue, body, marker),
            Self::Linear(provider) => provider.create_comment(issue, body, marker),
            Self::Github(provider) => provider.create_comment(issue, body, marker),
            Self::Gitlab(provider) => provider.create_comment(issue, body, marker),
        }
    }

    fn get_comment(&self, issue: u64, comment: CommentId) -> Result<CommentOutput, Self::Error> {
        match self {
            Self::Redmine(provider) => IssueProvider::get_comment(provider, issue, comment),
            Self::Local(provider) => IssueProvider::get_comment(provider, issue, comment),
            Self::Gitea(provider) => provider.issues().get_comment(issue, comment),
            Self::Forgejo(provider) => IssueProvider::get_comment(provider, issue, comment),
            Self::Jira(provider) => provider.get_comment(issue, comment),
            Self::Linear(provider) => provider.get_comment(issue, comment),
            Self::Github(provider) => provider.get_comment(issue, comment),
            Self::Gitlab(provider) => IssueProvider::get_comment(provider, issue, comment),
        }
    }

    fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.find_marker(issue, marker),
            Self::Local(provider) => provider.find_marker(issue, marker),
            Self::Gitea(provider) => provider.issues().find_marker(issue, marker),
            Self::Forgejo(provider) => provider.find_marker(issue, marker),
            Self::Jira(provider) => provider.find_marker(issue, marker),
            Self::Linear(provider) => provider.find_marker(issue, marker),
            Self::Github(provider) => provider.find_marker(issue, marker),
            Self::Gitlab(provider) => provider.find_marker(issue, marker),
        }
    }

    fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<CommentOutput>, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.list_comments_page(issue, page),
            Self::Local(provider) => provider.list_comments_page(issue, page),
            Self::Gitea(provider) => provider.issues().list_comments_page(issue, page),
            Self::Forgejo(provider) => provider.list_comments_page(issue, page),
            Self::Jira(provider) => provider.list_comments_page(issue, page),
            Self::Linear(provider) => Ok(crate::pagination::slice(
                provider.list_comments(issue)?,
                page,
            )),
            Self::Github(provider) => Ok(crate::pagination::slice(
                provider.list_comments(issue)?,
                page,
            )),
            Self::Gitlab(provider) => provider.list_comments_page(issue, page),
        }
    }

    fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, Self::Error> {
        match self {
            Self::Redmine(provider) => provider.list_comments(issue),
            Self::Local(provider) => provider.list_comments(issue),
            Self::Gitea(provider) => provider.issues().list_comments(issue),
            Self::Forgejo(provider) => provider.list_comments(issue),
            Self::Jira(provider) => provider.list_comments(issue),
            Self::Linear(provider) => provider.list_comments(issue),
            Self::Github(provider) => provider.list_comments(issue),
            Self::Gitlab(provider) => provider.list_comments(issue),
        }
    }
}

impl IssueProvider for LocalProvider {
    type Error = PhasegentError;

    fn capabilities(&self) -> ProviderCapabilities {
        LocalProvider::capabilities(self)
    }

    fn supports(&self, capability: Capability) -> bool {
        LocalProvider::supports(self, capability)
    }

    fn get_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        LocalProvider::get_issue(self, number)
    }

    fn search_issues(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<IssueSearchResult, Self::Error> {
        LocalProvider::search_issues(self, options)
    }

    fn search_issue_page(
        &self,
        options: &IssueSearchOptions,
    ) -> Result<crate::providers::api::IssueSummaryPage, Self::Error> {
        LocalProvider::search_issue_page(self, options)
    }

    fn create_issue(&self, title: &str, body: &str) -> Result<IssueSummary, Self::Error> {
        LocalProvider::create_issue(self, title, body)
    }

    fn update_body(&self, number: u64, body: &str) -> Result<IssueSummary, Self::Error> {
        LocalProvider::update_body(self, number, body)
    }

    fn close_issue(&self, number: u64) -> Result<IssueSummary, Self::Error> {
        LocalProvider::close_issue(self, number)
    }

    fn create_comment(
        &self,
        issue: u64,
        body: &str,
        marker: &str,
    ) -> Result<CommentOutput, Self::Error> {
        LocalProvider::create_comment(self, issue, body, marker)
    }

    fn get_comment(&self, issue: u64, comment: CommentId) -> Result<CommentOutput, Self::Error> {
        LocalProvider::get_comment(self, issue, comment.numeric()?)
    }

    fn find_marker(&self, issue: u64, marker: &str) -> Result<CommentOutput, Self::Error> {
        LocalProvider::find_marker(self, issue, marker)
    }

    fn list_comments(&self, issue: u64) -> Result<Vec<CommentOutput>, Self::Error> {
        LocalProvider::list_comments(self, issue)
    }
    fn list_comments_page(
        &self,
        issue: u64,
        page: crate::pagination::PageRequest,
    ) -> Result<crate::pagination::Paged<CommentOutput>, Self::Error> {
        LocalProvider::list_comments_page(self, issue, page)
    }
}
